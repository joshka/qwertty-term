//! One pane: [`Surface`], how the controller builds it, and how it draws.

use super::*;

/// One pane within a tab: the multiplied unit of (view + engine + io). A
/// single-leaf tab has exactly one of these; a split tab has one per pane, keyed
/// by [`SurfaceId`] in [`Tab::surfaces`].
pub(super) struct Surface {
    /// The vt engine (parser + terminal state), shared with this surface's
    /// termio parse thread. The parse thread locks it to apply pty output; the
    /// main pace tick locks it to render + drain replies
    /// (`docs/analysis/termio-hub.md` §3).
    pub(super) engine: Arc<Mutex<Engine>>,
    /// This surface's own terminal IO stack (rustix pty + read pipeline + mailbox
    /// writer loop). Dropping it joins the io threads.
    ///
    /// `None` for a **display-only** tmux pane surface (ADR 006 slice 5b-native):
    /// such a surface has no pty and no shell — its bytes arrive via `%output`
    /// through the control surface's [`TmuxSession`] Viewer, which owns the pane
    /// `Terminal` it renders (see [`Surface::display`]). Every pty write / resize
    /// / event drain is a no-op for it; input+resize routing to tmux panes is
    /// slice 5d.
    pub(super) io: Option<TabIo>,
    /// The render engine (cell buffers + Metal draw), if a Metal device exists.
    /// One per surface (multiple already coexist across tabs today).
    pub(super) render: Option<RenderEngine>,
    /// The font grid the renderer shapes through.
    pub(super) font: FontGrid,
    /// The current font size (drives font grid rebuilds).
    pub(super) font_size: FontSize,
    /// The user's `adjust-*` metric nudges, applied on every font-grid (re)build
    /// so a font-size change keeps the configured cell/underline/cursor overrides.
    pub(super) metric_modifiers: qwertty_term_font::metrics::ModifierSet,
    /// This pane's own terminal view (its layer is the presented IOSurface).
    pub(super) view: Retained<TerminalView>,
    /// Current grid dimensions (fit to this pane's rect, not the whole window).
    pub(super) cols: usize,
    pub(super) rows: usize,
    /// Backing scale (contentsScale) last applied.
    pub(super) scale: f64,
    /// This pane's current pixel rect within the tab container (device pixels),
    /// last applied by the layout pass. Used for divider resize + neighbour
    /// geometry.
    pub(super) rect: crate::splits::Rect,
    /// Last reported mouse cell (motion dedup for mouse reporting).
    pub(super) last_mouse_cell: Option<(i64, i64)>,
    /// The mouse buttons that went down in this pane and are still down.
    pub(super) held_buttons: crate::input::mouse::HeldButtons,
    /// Where the mouse is, in device pixels from the top left, or `None` outside the pane.
    pub(super) pointer: Option<(f32, f32)>,
    /// The viewport cell the mouse is currently over (`None` when outside the
    /// grid). Drives the OSC8 hyperlink hover underline (R7): passed to the
    /// renderer via `FrameOptions.hovered_cell`, which underlines every cell of
    /// a hovered link.
    pub(super) hovered_cell: Option<(usize, usize)>,
    /// Whether OSC 8 links work (`link-osc8`).
    pub(super) link_osc8: bool,
    /// This pane's selection-gesture state machine (click counting, word/line
    /// behaviors, drag threshold, autoscroll) — port of upstream
    /// `SelectionGesture.zig`. See [`crate::gesture`].
    pub(super) gesture: crate::gesture::SelectionGesture,
    /// Word-boundary codepoints for double/triple-click word selection
    /// (`selection-word-chars` config, or the built-in default set), shared from
    /// the controller.
    pub(super) word_boundaries: std::sync::Arc<[u32]>,
    /// Selection highlight colors resolved from the tab's theme at startup.
    pub(super) selection_colors: SelectionColors,
    /// The terminal's default background as `(r, g, b)` — the presented-frame
    /// coverage baseline.
    pub(super) default_bg: (u8, u8, u8),
    /// Debug frame-dump (env `QWERTTY_TERM_DUMP_FRAME`), if enabled.
    pub(super) frame_dump: Option<crate::frame_dump::FrameDump>,
    /// Max per-pixel L1 delta from `default_bg` in the most recently *presented*
    /// frame.
    pub(super) last_present_delta: i32,
    /// Mean Rec.601 luma of the most recently *presented* frame (`[0, 255]`).
    /// The dimming smoke asserts an unfocused pane's mean luma drops below the
    /// focused baseline. Only updated when `capture_present` is on.
    pub(super) last_present_luma: f64,
    /// Whether the render path reads the presented frame back each tick.
    pub(super) capture_present: bool,
    /// This pane's scrollback viewport offset in rows *up from the bottom*
    /// (0 = the live active area). The render path snapshots `snapshot_window`
    /// at this offset, so each split pane scrolls independently. Clamped to the
    /// pane's scrollback length on each wheel event; reset to 0 on key input
    /// (upstream `scroll-to-bottom.keystroke`, default on).
    pub(super) scrollback_offset: usize,
    /// Per-pane wheel accumulator (sub-cell pixel remainder). Port of
    /// upstream `mouse.pending_scroll_y`.
    pub(super) wheel: crate::scroll::WheelState,
    /// Mouse-selection anchor for a **display-only tmux pane** (ADR 006 slice
    /// 5d): the `(col, row, scrollback_offset)` of the left-button press, in
    /// this surface's visible-window space. A display pane's selection lives on
    /// the Viewer's pane `Terminal` (this surface's own engine is empty), so the
    /// anchor is tracked here and mapped through the pane terminal on each drag.
    /// `None` when not mid-drag. Unused by ordinary pty panes.
    pub(super) pane_sel_anchor: Option<(usize, usize, usize)>,
    /// Poison-resilience (app-hardening): set once this surface's engine mutex
    /// is observed poisoned — i.e. some thread (the io-reader parse thread is
    /// the field-observed culprit) panicked while holding the engine lock. A
    /// dead surface has had its io shut down and shows a "terminal crashed"
    /// banner; it is NOT closed, and it never panics the app. `Cell` so the
    /// `&self` [`Surface::engine`] accessor can flip it on first poison
    /// observation. See [`Surface::engine`] and [`Surface::mark_dead`].
    pub(super) dead: Cell<bool>,
    /// The short reason shown in the crash banner (e.g. the panic that poisoned
    /// the lock). `RefCell` for the same `&self`-accessor reason as `dead`.
    pub(super) dead_reason: RefCell<Option<String>>,
    /// Whether the one-shot crash banner has already been painted into the
    /// (recovered) engine. Prevents re-writing it every tick.
    pub(super) banner_drawn: Cell<bool>,
    /// This pane's scrollback-search state (needle, matches, current index).
    /// Drives the match highlights in [`Surface::render`] and the counter in
    /// the overlay. Empty/inactive when search is closed.
    pub(super) search: crate::search::SearchState,
    /// Set whenever the search-match highlight state changes (open/close, needle
    /// re-run, navigation) so the next [`Surface::render`] forces a full cell
    /// rebuild. The highlight is a host-side tint the engine's dirty tracking
    /// doesn't know about, so without this a needle change whose matches are
    /// already on screen (no viewport move, no dirtied row) would not repaint —
    /// the tint would never reach the GPU. Cleared once the forcing frame draws.
    pub(super) search_highlight_dirty: Cell<bool>,
    /// The AppKit search-bar overlay for this pane, created lazily on first
    /// Cmd+F and reused thereafter (shown/hidden). `None` until first opened.
    pub(super) search_overlay: Option<Retained<crate::search_overlay::SearchOverlay>>,
    /// Match-highlight tint colors (amber matches, salmon current), from the
    /// selection-tint family. Static defaults for slice 1.
    pub(super) match_colors: crate::selection::MatchColors,
    /// Unfocused-split dimming colors for this pane: the fill (configured, or
    /// this surface's own background) + overlay alpha. Applied in
    /// [`Surface::render`] when the pane is an unfocused member of a multi-pane
    /// tab. See [`crate::selection::dim_window`].
    pub(super) dim_colors: crate::selection::DimColors,
    /// When the current command's output started (`OSC 133 ; C`), for
    /// `notify-on-command-finish` timing. `Some` between a `C` mark and the
    /// matching `D`; `None` otherwise. Set/cleared in [`Surface::pump`].
    pub(super) command_started_at: Option<std::time::Instant>,
    /// Current OSC 9;4 progress-bar display state, or `None` when no bar is
    /// shown. Derived from the drained report + gated by `progress-style`.
    pub(super) progress: Option<crate::progress::ProgressDisplay>,
    /// When the current progress bar auto-clears if no further updates arrive
    /// (upstream's 15s timer). `None` when no bar is shown.
    pub(super) progress_deadline: Option<std::time::Instant>,
    /// The lazily-created `CALayer` that draws the progress bar as a bottom
    /// strip over this pane's terminal content. `None` until the first bar.
    pub(super) progress_layer: Option<Retained<CALayer>>,
    /// The live tmux control-mode session, present only while this surface is
    /// running `tmux -CC` (constructed on the `Enter` the DCS `1000p` seam
    /// emits, dropped on `Exit`). [`Surface::pump`] drains
    /// `take_tmux_notifications` into it, writes its outgoing command bytes back
    /// to this surface's own pty (control mode is in-band), and surfaces its
    /// [`ReconcilePlan`](crate::tmux_reconcile::ReconcilePlan) for the native
    /// tab/split layer (ADR 006 slice 5c). `None` for an ordinary shell pane.
    pub(super) tmux: Option<crate::tmux_session::TmuxSession>,
    /// The app's configured palette/theme (the same `Colors` this surface's own
    /// engine was built with). Threaded into [`TmuxSession::new`] so tmux panes
    /// render on the user's theme, not the engine default (ADR 006 theme fix).
    pub(super) startup_colors: qwertty_term_vt::terminal::Colors,
    /// Set on a **display-only** tmux pane surface (ADR 006 slice 5b-native):
    /// this surface renders a `Terminal` it does *not* own — the one the control
    /// surface's [`TmuxSession`] Viewer owns for this tmux pane. The render pass
    /// snapshots that foreign terminal by reference each frame
    /// ([`Controller::render_tmux_panes`]); this surface's own [`Surface::engine`]
    /// stays empty and unused. `None` for an ordinary shell pane (which renders
    /// its own engine). See [`DisplaySource`].
    pub(super) display: Option<DisplaySource>,
    /// Whether the program is holding back its output (mode 2026).
    pub(super) sync_hold: sync_output::Hold,
    /// The last frame of this pane, to tell whether the next one differs.
    pub(super) shown: redraw::Shown,
    /// How long the terminal of this pane hasn't changed, also while it's hidden.
    /// The service tick updates it. It means nothing for a tmux pane
    /// (`display`), whose terminal is in the session of its control surface.
    pub(super) quiet: redraw::Quiet,
    /// Whether the pane was hidden and its GPU memory is free.
    pub(super) gpu_released: bool,
}

/// Lock an engine mutex, recovering a poisoned lock instead of panicking.
///
/// Returns the guard and whether the lock was poisoned. Poison means a thread
/// panicked while holding this lock (the io-reader/parse thread is the
/// field-observed culprit — see `crate::termio`). `PoisonError::into_inner`
/// hands back the guard regardless: the engine's memory is always valid to
/// read (Rust guarantees no cross-poison UB), so a poisoned engine is safe for
/// a final render and a one-shot banner write. This is the whole poison-
/// resilience mechanism; we do not switch mutex crates. Callers use the
/// `poisoned` flag to mark the owning surface dead.
pub(super) fn lock_or_recover(engine: &Mutex<Engine>) -> (std::sync::MutexGuard<'_, Engine>, bool) {
    match engine.lock() {
        Ok(guard) => (guard, false),
        Err(poison) => (poison.into_inner(), true),
    }
}

/// What one [`Surface::pump`] observed this tick: whether the shell exited,
/// the latest password-input mode change (if any), and whether a BEL rang.
#[derive(Default)]
pub(super) struct PumpResult {
    pub(super) exited: bool,
    pub(super) password: Option<bool>,
    pub(super) bell: bool,
    /// The window size that the program has asked for.
    pub(super) resize_window: Option<ResizeWindow>,
    /// The most recent OSC 9 / OSC 777 desktop notification `(title, body)`
    /// observed this tick, if any (latest-wins per frame).
    pub(super) notification: Option<(String, String)>,
    /// What programs asked of the clipboard, oldest first.
    pub(super) clipboard: Vec<ClipboardRequest>,
    /// What programs in tmux panes asked of the clipboard, and the panes' surfaces.
    pub(super) tmux_clipboard: Vec<(SurfaceId, ClipboardRequest)>,
    /// A command that finished this tick (OSC 133 `C`→`D`) as
    /// `(exit_code, elapsed)`, for `notify-on-command-finish`.
    pub(super) command_finished: Option<(Option<i32>, std::time::Duration)>,
    /// The latest OSC 9;4 progress report observed this tick, if any.
    pub(super) progress_report: Option<qwertty_term_vt::osc::ProgressReport>,
    /// A tmux control-mode native-surface reconcile plan produced this tick, if
    /// the window/pane tree changed (ADR 006 slice 5c). The controller applies
    /// it to native tabs/splits after the per-surface borrow drops.
    pub(super) tmux_plan: Option<crate::tmux_reconcile::ReconcilePlan>,
    /// tmux left control mode this tick (`Exit`): the controller tears down the
    /// native tabs bound to this surface's session.
    pub(super) tmux_exit: bool,
    /// A tmux-initiated active-pane change this tick: the surface the app should
    /// move keyboard focus to (ADR 006 slice 5e — tmux→app focus sync).
    pub(super) tmux_focus: Option<SurfaceId>,
}

impl Surface {
    /// Lock the shared engine, degrading a *poisoned* lock to a dead surface
    /// instead of panicking the whole app.
    ///
    /// Poison resilience (app-hardening, field-observed cascade): the engine is
    /// shared `Arc<Mutex<Engine>>` with this surface's io-reader/parse thread
    /// (see the parse sink in `crate::termio`). If that thread panics *while
    /// holding the lock* — a real field crash did exactly this — the mutex is
    /// poisoned. The previous `.expect("engine mutex poisoned")` here turned the
    /// main thread's very next lock into a panic that took down the entire app
    /// with *every* tab. Now we instead recover the guard via
    /// [`PoisonError::into_inner`]: the engine's bytes are still valid to READ
    /// (Rust guarantees no memory-unsafety across a poison; at worst the
    /// terminal grid is one half-applied batch stale — perfectly fine for a
    /// final render), so we hand back a live guard and mark THIS surface dead.
    /// The pace tick ([`Controller::tick`]) then shuts this pane's io down and
    /// shows a "terminal crashed" banner; other panes/tabs are untouched.
    ///
    /// We do not switch mutex crates (the task forbids it) — `into_inner` on the
    /// std `PoisonError` is the whole mechanism.
    pub(super) fn engine(&self) -> std::sync::MutexGuard<'_, Engine> {
        match lock_or_recover(&self.engine) {
            (guard, false) => guard,
            (guard, true) => {
                // First observation of poison flips this surface to dead so the
                // next tick tears its io down + banners it. The engine data is
                // still readable, so return the recovered guard.
                if !self.dead.get() {
                    self.dead.set(true);
                    *self.dead_reason.borrow_mut() =
                        Some("engine thread panicked (lock poisoned)".to_string());
                }
                guard
            }
        }
    }

    /// Write bytes to this surface's pty, if it has one. A display-only tmux
    /// pane surface ([`Surface::display`] set) has no pty — its bytes arrive via
    /// `%output` through the Viewer — so the write is silently dropped. Routing
    /// real input to a tmux pane (`send-keys`) is slice 5d.
    pub(super) fn send_pty(&self, bytes: &[u8]) {
        #[cfg(test)]
        super::input::tests::record(self.view.surface(), bytes);
        if let Some(io) = &self.io {
            io.write(bytes);
        }
    }

    /// This surface's display-only source, if it is a tmux pane surface.
    pub(super) fn display_source(&self) -> Option<DisplaySource> {
        self.display
    }

    /// Whether this surface has been marked dead by a poison observation.
    pub(super) fn is_dead(&self) -> bool {
        self.dead.get()
    }

    /// The short crash reason, if dead.
    fn dead_reason(&self) -> Option<String> {
        self.dead_reason.borrow().clone()
    }

    /// Rebuild the render target + grid for this pane's current view size and
    /// scale, resizing the engine + pty to match. `focused` drives the
    /// hollow-cursor treatment on the next render.
    pub(super) fn reflow(&mut self) {
        self.apply_contents_scale();
        let (cols, rows) = self.current_grid_size();
        if cols != self.cols || rows != self.rows {
            self.resize_grid(cols, rows);
        }
    }

    /// Give the engine and the pty a new grid size or cell size.
    fn resize_grid(&mut self, cols: usize, rows: usize) {
        self.cols = cols;
        self.rows = rows;
        self.engine().resize(cols, rows);
        // A display-only tmux pane surface has no pty to resize; its grid is
        // driven by tmux's layout, and native→tmux resize is slice 5d.
        if let Some(io) = &self.io {
            io.resize(
                cols as u16,
                rows as u16,
                self.font.cell_width,
                self.font.cell_height,
            );
        }
    }

    /// Apply this pane's backing scale to its host render layer's contentsScale.
    fn apply_contents_scale(&self) {
        self.view.host_layer().set_contents_scale(self.scale);
    }

    /// The grid size that fits this pane view's current pixel bounds.
    fn current_grid_size(&self) -> (usize, usize) {
        let bounds = self.view.bounds();
        let w = (bounds.size.width * self.scale) as usize;
        let h = (bounds.size.height * self.scale) as usize;
        geometry::grid_size(w, h, self.font.cell_width, self.font.cell_height)
    }

    /// Rebuild the font grid at this pane's current font size × backing scale,
    /// re-applying the configured `adjust-*` metric nudges.
    pub(super) fn rebuild_font(&mut self, family: Option<&str>) {
        let px = (self.font_size.get() as f64) * self.scale;
        if let Ok(fg) = font::build(family, px, &self.metric_modifiers) {
            self.font = fg;
            // Tell the render engine the font grid was rebuilt: adopt the new
            // cell metrics (projection/target/placement) and invalidate its
            // per-slot atlas-upload trackers, so the fresh atlas re-uploads into
            // every swap-chain slot. Without this the zoom renders garbled — new
            // glyph instances sampling the stale old-size atlas.
            if let Some(render) = self.render.as_mut() {
                render.on_font_rebuilt(self.font.cell_width, self.font.cell_height);
            }
            self.engine()
                .set_cell_size(self.font.cell_width, self.font.cell_height);
            // Resize even if the same number of cells still fits: the size in
            // pixels has changed, and programs can ask for it.
            self.apply_contents_scale();
            let (cols, rows) = self.current_grid_size();
            self.resize_grid(cols, rows);
        }
    }

    /// Per-tick IO servicing for this pane. Returns whether its child shell
    /// exited (so the caller closes this surface). `title_sink` receives the
    /// title/password state so the tab can reflect the *focused* pane's title in
    /// the window title.
    pub(super) fn pump(&mut self) -> PumpResult {
        // A display-only tmux pane surface has no pty and no engine of its own to
        // service — its bytes flow through the control surface's `TmuxSession`
        // (pumped when that control surface is pumped) and it renders that
        // session's pane `Terminal` by reference in `render_tmux_panes`. Nothing
        // to drain here.
        if self.display.is_some() {
            return PumpResult::default();
        }
        // A poison-dead surface has (or is about to have) its io shut down; skip
        // all io servicing for it. It is neither "exited" (which would close it)
        // nor generating password events — it just shows its crash banner.
        if self.is_dead() {
            return PumpResult::default();
        }
        // `take_output`/`take_bell` lock the engine; if the parse thread poisoned
        // the lock, `engine()` recovers it and flips `dead`, so re-check before
        // touching io. Drain both under one lock.
        let resize_window = self.engine().take_resize_window();
        let (out, bell, notification, clipboard, boundaries, progress_report, tmux_notifications) = {
            let mut engine = self.engine();
            (
                engine.take_output(),
                engine.take_bell(),
                engine.take_notification(),
                engine.take_clipboard_requests(),
                engine.take_command_boundaries(),
                engine.take_progress_report(),
                engine.take_tmux_notifications(),
            )
        };
        if self.is_dead() {
            return PumpResult::default();
        }
        if !out.is_empty() {
            self.send_pty(&out);
        }
        // tmux control-mode lifecycle (ADR 006 slice 5c). Feed the drained
        // notifications to this surface's live `TmuxSession` — created on the
        // `Enter` the DCS `1000p` seam emits — write its outgoing command bytes
        // back to this same pty (control mode is in-band), and surface its
        // reconcile plan / exit for the native tab layer.
        let tmux = self.pump_tmux(tmux_notifications);
        // Pair OSC 133 `C` (output start) with the following `D` (command end)
        // to time each command for `notify-on-command-finish`. Multiple
        // commands finishing in one ~16ms tick is vanishingly rare; keep the
        // most recent finish for this tick.
        let mut command_finished: Option<(Option<i32>, std::time::Duration)> = None;
        for boundary in boundaries {
            match boundary {
                qwertty_term_vt::stream::CommandBoundary::OutputStart => {
                    self.command_started_at = Some(std::time::Instant::now());
                }
                qwertty_term_vt::stream::CommandBoundary::End { exit_code } => {
                    if let Some(start) = self.command_started_at.take() {
                        command_finished = Some((exit_code, start.elapsed()));
                    }
                }
            }
        }
        let mut exited = false;
        let mut password: Option<bool> = None;
        let io_events = self
            .io
            .as_ref()
            .map(|io| io.drain_events())
            .unwrap_or_default();
        for event in io_events {
            match event {
                IoEvent::ChildExited { exit_code, .. } => {
                    if exit_code != 0 {
                        eprintln!("qwertty-term: shell exited with code {exit_code}");
                    }
                    exited = true;
                }
                IoEvent::PasswordInput(active) => {
                    password = Some(active);
                }
            }
        }
        PumpResult {
            exited,
            password,
            bell,
            resize_window,
            notification,
            clipboard,
            tmux_clipboard: tmux.clipboard,
            command_finished,
            progress_report,
            tmux_plan: tmux.plan,
            tmux_exit: tmux.exit,
            tmux_focus: tmux.focus,
        }
    }

    /// Bring a poison-dead surface to rest exactly once: shut its io down (the
    /// parse thread is already gone, but this joins the writer/exit threads and
    /// releases the pty) and paint a one-shot "terminal crashed" banner into the
    /// (recovered) engine so the pane visibly reports the crash instead of
    /// freezing on a stale frame. Idempotent via `banner_drawn`.
    ///
    /// Writing the banner through the recovered engine is safe: `Engine::write`
    /// is pure Rust over memory the `Terminal` owns, so a poisoned-but-recovered
    /// engine cannot be driven into memory-unsafety; the worst case is a cosmetic
    /// glitch on a pane we are already tearing down. This is the "reuse/extend
    /// the child-exited banner path" the task asks for — a child exit closes the
    /// pane, but a *crash* keeps it open with this banner so the user sees why.
    pub(super) fn settle_dead(&mut self) {
        if self.banner_drawn.get() {
            return;
        }
        self.banner_drawn.set(true);
        if let Some(io) = &mut self.io {
            io.shutdown();
        }

        let reason = self.dead_reason().unwrap_or_else(|| "unknown".to_string());
        // A simple, self-contained banner: reset the screen, move to home, and
        // print a bold red line. Bytes only — no engine methods beyond `write`.
        let banner = format!(
            "\x1b[2J\x1b[H\x1b[1;31m[terminal crashed — {reason}]\x1b[0m\r\n\
             \x1b[0mThis pane's engine thread panicked; its shell has been \
             stopped.\r\nClose this pane to dismiss.\r\n",
        );
        // Lock, recovering the guard whether or not it is poisoned (it always is
        // by the time we get here, but be robust): either way we get a live guard
        // over the engine's owned memory and write the banner.
        let (mut guard, _poisoned) = lock_or_recover(&self.engine);
        guard.write(banner.as_bytes());
    }

    /// Render one frame into this pane's layer. `focused` selects the hollow
    /// (unfocused) vs. solid cursor via `FrameOptions.focused` — the renderer
    /// draws a hollow box for an unfocused pane at no extra cost. `is_split` is
    /// whether this pane's tab has more than one pane; when it does and this pane
    /// is unfocused, the snapshot is dimmed toward the fill color (upstream
    /// `unfocused-split-opacity`, replicated CPU-side like the selection tint).
    /// Apply an OSC 9;4 progress report: derive the display state (or clear on
    /// `Remove`) and (re)arm the 15s auto-clear timer.
    pub(super) fn set_progress(
        &mut self,
        report: qwertty_term_vt::osc::ProgressReport,
        now: std::time::Instant,
    ) {
        self.progress = crate::progress::ProgressDisplay::from_report(report);
        self.progress_deadline = self.progress.map(|_| now + crate::progress::AUTO_CLEAR);
    }

    /// Clear the progress bar if its auto-clear deadline has passed (upstream's
    /// 15s no-update timeout).
    pub(super) fn tick_progress_autoclear(&mut self, now: std::time::Instant) {
        if let Some(deadline) = self.progress_deadline
            && now >= deadline
        {
            self.progress = None;
            self.progress_deadline = None;
        }
    }

    /// Sync the progress-bar `CALayer` to the current [`Self::progress`] state: a
    /// bottom strip filled to the progress fraction (full width when
    /// indeterminate), colored by category, drawn over this pane's terminal
    /// content. Hidden when there is no bar. Implicit layer animations are
    /// disabled so it tracks resize/updates instantly.
    pub(super) fn sync_progress_layer(&mut self) {
        let host = self.view.host_layer().as_layer();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        match self.progress {
            None => {
                if let Some(layer) = &self.progress_layer {
                    layer.setHidden(true);
                }
            }
            Some(display) => {
                let bounds = host.bounds();
                let width = bounds.size.width;
                let bar_height = 3.0_f64;
                let frac = if display.indeterminate {
                    1.0
                } else {
                    display.fraction
                };
                let (r, g, b) = match display.category {
                    crate::progress::ProgressCategory::Normal => (0.20, 0.52, 1.0),
                    crate::progress::ProgressCategory::Error => (0.90, 0.20, 0.20),
                    crate::progress::ProgressCategory::Paused => (0.95, 0.60, 0.15),
                };
                let alpha = if display.indeterminate { 0.5 } else { 1.0 };
                let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha);
                let layer = self.progress_layer.get_or_insert_with(|| {
                    let l = CALayer::new();
                    host.addSublayer(&l);
                    l
                });
                layer.setHidden(false);
                // CALayer geometry is bottom-left origin, so y=0 is the pane's
                // bottom edge — where the progress bar sits.
                layer.setFrame(NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(width * frac, bar_height),
                ));
                layer.setBackgroundColor(Some(&color.CGColor()));
            }
        }
        CATransaction::commit();
    }

    /// Draw this pane if its frame would differ from the last one.
    pub(super) fn render(&mut self, focused: bool, is_split: bool) {
        if self.render.is_none() {
            return;
        }
        let overlay = self.overlay(focused, is_split);
        let mut hold = std::mem::take(&mut self.sync_hold);
        let mut engine = self.engine();
        let changed = engine
            .prepare_frame(&mut hold, std::time::Instant::now())
            .map(|revision| (revision, self.redraw(revision, &overlay)))
            .filter(|(_, redraw)| *redraw != Redraw::No);
        let Some((revision, redraw)) = changed else {
            drop(engine);
            self.sync_hold = hold;
            return;
        };
        // Resolve the selection range first (immutable borrow), then take
        // the per-frame tracking capture (which mutably clears dirty state).
        let range = engine
            .selection()
            .and_then(|(start, end, rect)| engine.screen_range(start, end, rect));
        let window = engine.snapshot_window_tracking(self.scrollback_offset);
        // Under the same lock, so that the matches fit the text in the snapshot.
        let matches = engine.search_visible(window.window_top, window.window.len());
        drop(engine);
        self.sync_hold = hold;
        self.render_window(window, range, matches, revision, overlay, redraw);
    }

    /// Everything that the app itself adds to a frame.
    pub(super) fn overlay(&self, focused: bool, is_split: bool) -> Overlay {
        Overlay {
            scrollback_offset: self.scrollback_offset,
            focused,
            is_split,
            hovered_cell: self.hovered_cell,
            link_osc8: self.link_osc8,
            selection_colors: self.selection_colors,
            match_colors: self.match_colors,
            dim_colors: self.dim_colors,
            search: self
                .search
                .is_active()
                .then(|| (self.search.count(), self.search.current_index())),
            preedit: self.view.preedit(),
        }
    }

    /// Whether the next frame would differ from the last one.
    pub(super) fn redraw(&self, revision: Revision, overlay: &Overlay) -> Redraw {
        // A new needle can have as many matches as the last one.
        if self.search_highlight_dirty.get() {
            return Redraw::Everything;
        }
        match self.shown.check(revision, overlay) {
            // The smokes measure every frame.
            Redraw::No if self.capture_present => Redraw::Changes,
            redraw => redraw,
        }
    }

    /// Free the GPU memory of a pane that nobody can see. It is drawn again when
    /// it's visible.
    pub(super) fn release_gpu(&mut self) {
        if self.gpu_released || self.capture_present {
            return;
        }
        let Some(render) = self.render.as_mut() else {
            return;
        };
        self.gpu_released = true;
        self.shown.forget();
        // Without a new swap chain the old one stays, and only the memory isn't free.
        let _ = render.release_gpu_resources();
    }

    /// Draw one already-captured [`SnapshotWindow`] through this surface's render
    /// engine + font grid, applying the selection / search / unfocused-dim CPU
    /// tint passes, then present it.
    ///
    /// Factored out of [`Surface::render`] so a **display-only tmux pane
    /// surface** (ADR 006 slice 5b-native) can render a `SnapshotWindow`
    /// captured *by reference* from the control surface's Viewer-owned pane
    /// `Terminal` — a terminal this surface does not own — instead of its own
    /// (empty) engine. The normal path passes the surface's own tracking
    /// snapshot + selection range; the tmux path passes the foreign pane's
    /// snapshot and no search matches (search on tmux panes is slice 5d).
    pub(super) fn render_window(
        &mut self,
        mut window: qwertty_term_vt::snapshot::SnapshotWindow,
        range: Option<ScreenRange>,
        (matches, current): (Vec<ScreenRange>, Option<usize>),
        revision: Revision,
        overlay: Overlay,
        redraw: Redraw,
    ) {
        let (focused, is_split) = (overlay.focused, overlay.is_split);
        if self.render.is_none() {
            return;
        }
        if let Some(range) = range {
            tint_selection(&mut window, range, self.selection_colors);
        }
        // Search matches come second, so that they show on top of the selection.
        crate::selection::tint_matches(&mut window, &matches, current, self.match_colors);
        // Unfocused-split dimming: the final CPU-side tint pass, applied only to
        // an unfocused pane of a multi-pane tab (upstream's `isSplit &&
        // !isFocusedSurface` gate). Blends every cell toward the fill color at
        // the overlay alpha, replicating upstream's translucent overlay. The
        // focused pane and single-pane tabs are never dimmed.
        if is_split && !focused {
            crate::selection::dim_window(&mut window, self.dim_colors);
        }
        let snapshot = FullSnapshot::from_window(window).with_preedit(overlay.preedit.clone());
        // Without a cursor in view, the input method's window stays where it was.
        if let Some(cursor) = snapshot.cursor() {
            self.view.set_cursor_place(CursorPlace {
                col: cursor.col,
                row: cursor.row,
                cols: snapshot.cols(),
                cell_width: f64::from(self.font.cell_width) / self.scale,
                cell_height: f64::from(self.font.cell_height) / self.scale,
            });
        }
        let render = self.render.as_mut().expect("checked above");
        // What the app adds to a frame marks no rows as changed in the terminal,
        // so the renderer has to be told to rebuild them all.
        let force_full_rebuild = redraw == Redraw::Everything;
        self.search_highlight_dirty.set(false);
        // If a frame fails, the next one draws everything.
        self.shown.forget();
        self.gpu_released = false;
        let opts = FrameOptions {
            focused,
            hovered_cell: self.hovered_cell,
            osc8_links: self.link_osc8,
            force_full_rebuild,
            ..FrameOptions::default()
        };
        render.update_frame(&snapshot, &mut self.font.grid, opts);
        if render.sync_atlas(&self.font.grid).is_err() {
            return;
        }

        if self.capture_present {
            let (sw, sh) = render.screen_size();
            if let Ok(Some(pixels)) = render.draw_and_present_readback(self.view.host_layer()) {
                self.last_present_delta = crate::frame_dump::max_bg_delta(&pixels, self.default_bg);
                self.last_present_luma = crate::frame_dump::mean_luma(&pixels);
                if let Some(dump) = self.frame_dump.as_mut()
                    && dump.should_dump()
                {
                    dump.write(&pixels, sw, sh);
                }
                self.shown.drawn(revision, overlay);
            }
        } else {
            if let Ok(true) = render.draw_and_present(self.view.host_layer()) {
                self.shown.drawn(revision, overlay);
            }
        }
    }

    /// Apply a focus change to THIS surface (per-pane focus reporting,
    /// app-hardening). Two effects, both per-SURFACE (previously the tab drove
    /// them per-tab, so a split tab's password poll + mode-1004 reporting were
    /// wrong for the unfocused panes):
    ///
    /// 1. `io.focus(focused)` starts/stops this pane's 200ms termios password
    ///    poll (the hub's `Writer::focus` → `Exec.focusGained` timer flag).
    /// 2. If this pane's program enabled focus reporting (mode 1004,
    ///    `engine.focus_reporting()`), emit `CSI I` on focus-in / `CSI O` on
    ///    focus-out to its pty — the bytes a 1004 app expects. This mirrors
    ///    upstream `Surface.focusCallback` (which sets `io.focused` then, under
    ///    mode 1004, writes `focus_in`/`focus_out`) and the reference spike's
    ///    `Event::WindowFocused` handler. A dead (poisoned) pane is skipped — its
    ///    io is shut down.
    pub(super) fn set_focus(&mut self, focused: bool) {
        if self.is_dead() {
            return;
        }
        // A display-only tmux pane surface has no pty: focus (and its 1004
        // reporting) is routed to tmux in slice 5d, not here.
        let Some(io) = &self.io else {
            return;
        };
        io.focus(focused);
        // Only emit the 1004 report if the program asked for it. `engine()`
        // degrades a poisoned lock to a dead surface (and returns), so re-check.
        let reporting = self.engine().focus_reporting();
        // While `tmux -CC` runs, this would end up in front of its next command.
        if self.is_dead() || !reporting || self.tmux.is_some() {
            return;
        }
        // CSI I = focus in, CSI O = focus out (xterm mode 1004).
        let bytes: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
        self.send_pty(bytes);
    }
}

impl Controller {
    /// Build one [`Surface`] (view + engine + PTY + renderer) for `tab`, with a
    /// fresh `surface` id and provisional grid at `scale`. Shared by the initial
    /// pane in [`spawn_tab`] and every [`new_split`](Self::new_split). Spawns the
    /// shell in `cwd`. The pane view is created but not yet framed / added to a
    /// container (the caller lays it out).
    pub(super) fn build_surface(
        &self,
        mtm: MainThreadMarker,
        tab: TabId,
        surface: SurfaceId,
        scale: f64,
        cwd: Option<&std::path::Path>,
    ) -> Option<Surface> {
        self.build_surface_with(mtm, tab, surface, scale, cwd, None)
    }

    /// Build a **display-only** tmux pane surface (ADR 006 slice 5b-native): a
    /// [`Surface`] with **no pty and no shell** (`io: None`) that renders the
    /// pane `Terminal` owned by `control`'s [`TmuxSession`] Viewer, sourced by
    /// reference each frame in [`Controller::render_tmux_panes`]. Its own engine
    /// is created (to satisfy the struct + any incidental `engine()` read) but
    /// stays empty and is never fed. `surface` must be the
    /// [`Reconciler`](crate::tmux_reconcile::Reconciler)-minted id for this tmux
    /// pane, so [`TmuxSession::pane_terminal`](crate::tmux_session::TmuxSession::pane_terminal)
    /// resolves it back to the right pane.
    pub(super) fn build_display_surface(
        &self,
        mtm: MainThreadMarker,
        tab: TabId,
        surface: SurfaceId,
        scale: f64,
        control: DisplaySource,
    ) -> Option<Surface> {
        self.build_surface_with(mtm, tab, surface, scale, None, Some(control))
    }

    /// Shared body of [`build_surface`](Self::build_surface) and
    /// [`build_display_surface`](Self::build_display_surface). When `display` is
    /// `Some`, no pty is spawned (`io: None`) and the surface renders a foreign
    /// tmux pane terminal; otherwise it spawns a shell in `cwd` and renders its
    /// own engine, exactly as before.
    fn build_surface_with(
        &self,
        mtm: MainThreadMarker,
        tab: TabId,
        surface: SurfaceId,
        scale: f64,
        cwd: Option<&std::path::Path>,
        display: Option<DisplaySource>,
    ) -> Option<Surface> {
        let (
            family,
            default_size,
            startup_colors,
            selection_colors,
            dim_alpha,
            dim_fill,
            mods,
            word_boundaries,
            link_osc8,
            vt_toggles,
        ) = {
            let s = self.0.borrow();
            (
                s.font_family.clone(),
                s.default_font_size,
                s.startup_colors.clone(),
                s.selection_colors,
                s.unfocused_dim_alpha,
                s.unfocused_dim_fill,
                s.metric_modifiers.clone(),
                s.word_boundaries.clone(),
                s.link_osc8,
                VtToggles {
                    title_report: s.title_report,
                    enquiry_response: s.enquiry_response.clone(),
                    osc_color_report_format: s.osc_color_report_format,
                    color_scheme: s.color_scheme(),
                    image_storage_limit: s.image_storage_limit,
                    clipboard: s.program_clipboard.engine_settings(),
                    scrollback_limits: s.scrollback_limits,
                    grapheme_width: s.grapheme_width,
                },
            )
        };

        let font_size = FontSize::new(default_size);
        let fg = font::build(family.as_deref(), (font_size.get() as f64) * scale, &mods).ok()?;
        let (cw, ch) = (fg.cell_width, fg.cell_height);
        let init_w = (INITIAL_WIDTH * scale) as usize;
        let init_h = (INITIAL_HEIGHT * scale) as usize;
        let (cols, rows) = geometry::grid_size(init_w, init_h, cw, ch);

        let default_bg = startup_colors
            .background
            .get()
            .map(|c| (c.r, c.g, c.b))
            .unwrap_or((0x18, 0x18, 0x18));

        // Keep a copy of the configured palette for this surface's tmux session
        // (if it ever runs `tmux -CC`); the original is moved into the engine.
        let tmux_colors = startup_colors.clone();
        let mut engine_inner =
            Engine::with_options(cols, rows, startup_colors, vt_toggles.scrollback_limits);
        engine_inner.set_grapheme_width(vt_toggles.grapheme_width);
        vt_toggles.apply(&mut engine_inner);
        engine_inner.set_cell_size(cw, ch);
        let engine = Arc::new(Mutex::new(engine_inner));
        // A display-only tmux pane surface has no pty: its bytes arrive via
        // `%output` through the control surface's Viewer, which owns the
        // `Terminal` this surface renders. Everything else (font, render engine,
        // view) is identical to a normal pane.
        let io = match display {
            None => Some(
                TabIo::spawn(Arc::clone(&engine), cols as u16, rows as u16, cw, ch, cwd).ok()?,
            ),
            Some(_) => None,
        };
        let render = RenderEngine::new(cw, ch).ok();

        let frame_dump = crate::frame_dump::FrameDump::from_env(tab.0, surface.0);
        let capture_present =
            frame_dump.is_some() || std::env::var_os("QWERTTY_TERM_ASSERT_PRESENT").is_some();

        let controller_ptr: *const Controller = self;
        let view = TerminalView::new(mtm, tab, surface, controller_ptr);
        // Pin the surface flush to the visual top (kills the sub-cell dark band).
        view.pin_surface_to_top();

        Some(Surface {
            engine,
            io,
            render,
            font: fg,
            font_size,
            metric_modifiers: mods,
            view,
            cols,
            rows,
            scale,
            rect: crate::splits::Rect::new(0.0, 0.0, 0.0, 0.0),
            last_mouse_cell: None,
            held_buttons: Default::default(),
            pointer: None,
            hovered_cell: None,
            link_osc8,
            gesture: crate::gesture::SelectionGesture::new(),
            word_boundaries,
            selection_colors,
            default_bg,
            frame_dump,
            last_present_delta: 0,
            last_present_luma: 0.0,
            capture_present,
            scrollback_offset: 0,
            wheel: crate::scroll::WheelState::default(),
            pane_sel_anchor: None,
            dead: Cell::new(false),
            dead_reason: RefCell::new(None),
            banner_drawn: Cell::new(false),
            search: crate::search::SearchState::default(),
            search_highlight_dirty: Cell::new(false),
            search_overlay: None,
            match_colors: crate::selection::MatchColors::default(),
            dim_colors: crate::selection::DimColors {
                // Dim toward the configured fill, else this surface's own
                // terminal background (upstream `unfocused-split-fill ??
                // background`).
                fill: dim_fill.unwrap_or_else(|| {
                    qwertty_term_vt::color::Rgb::new(default_bg.0, default_bg.1, default_bg.2)
                }),
                overlay_alpha: dim_alpha,
                // Resolve `Default` fg/bg the way the renderer paints them so the
                // CPU dim matches the presented pixels: fg falls back to the
                // renderer's `FrameOptions::default_fg` (0xd8d8d8), bg to this
                // surface's terminal background.
                default_fg_fallback: qwertty_term_vt::color::Rgb::new(0xd8, 0xd8, 0xd8),
                default_bg_fallback: qwertty_term_vt::color::Rgb::new(
                    default_bg.0,
                    default_bg.1,
                    default_bg.2,
                ),
            },
            command_started_at: None,
            progress: None,
            progress_deadline: None,
            progress_layer: None,
            sync_hold: sync_output::Hold::default(),
            shown: redraw::Shown::default(),
            quiet: redraw::Quiet::new(std::time::Instant::now()),
            gpu_released: false,
            tmux: None,
            startup_colors: tmux_colors,
            display,
        })
    }
}
