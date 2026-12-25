//! Smoke tests that drive the running app, and what they inspect. `AppDelegate` starts them.

use super::*;

impl Controller {
    /// The plain-text screen dump of the active tab's *focused* surface
    /// (smoke/test only).
    pub fn active_screen_text(&self) -> Option<String> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        let t = state.tabs.get(&tab)?;
        let focused = t.tree.focused();
        let s = t.surfaces.get(&focused)?;
        // A display-only tmux pane surface has an empty own engine; its rendered
        // content lives in the control surface's Viewer-owned pane `Terminal`.
        // Read that back so the type-smoke (and any screen-text probe) sees what
        // the pane actually shows (ADR 006 slice 5d).
        if let Some(src) = s.display_source() {
            return state
                .tabs
                .get(&src.control_tab)
                .and_then(|ct| ct.surfaces.get(&src.control_surface))
                .and_then(|cs| cs.tmux_session())
                .and_then(|sess| sess.pane_terminal(focused))
                .map(|term| term.plain_string());
        }
        Some(s.engine().screen_dump())
    }

    /// The active tab's most recently *presented* frame coverage: the max
    /// per-pixel L1 delta from the theme background in the last frame actually
    /// attached to the CoreAnimation layer (smoke/test only; only populated
    /// when presented-pixel capture is enabled — `QWERTTY_TERM_ASSERT_PRESENT`
    /// or a frame dump). `None` if there is no active tab. A value near `0`
    /// means the presented surface was blank (background only); a large value
    /// means real glyph/foreground pixels reached the layer.
    pub fn active_present_delta(&self) -> Option<i32> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| s.last_present_delta)
    }

    /// Whether the focused pane of the active tab has its search bar open
    /// (smoke/test, and used by the view to gate the Escape chord so a plain
    /// Escape still reaches the PTY when not searching).
    pub fn active_search_is_active(&self) -> bool {
        let state = self.0.borrow();
        let Some(tab) = state.registry.active() else {
            return false;
        };
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| s.search_is_active())
            .unwrap_or(false)
    }

    /// The focused pane's search match count (smoke/test).
    pub fn active_search_match_count(&self) -> Option<usize> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| s.search_match_count())
    }

    /// The focused pane's current (navigated-to) match index (smoke/test).
    pub fn active_search_current_index(&self) -> Option<usize> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .and_then(|s| s.search_current_index())
    }

    /// The focused pane's current search needle (smoke/test).
    pub fn active_search_needle(&self) -> Option<String> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| s.search_needle())
    }

    /// Smoke/test: fire the focused pane's search overlay prev/next/close button
    /// through the real target-action path. The overlay handle is cloned out and
    /// the borrow dropped first, because the button action re-enters the
    /// controller (search_navigate_* / search_end).
    pub fn active_search_click_button(&self, button: crate::searchkeys::SearchButton) {
        use crate::searchkeys::SearchButton;
        let overlay = {
            let state = self.0.borrow();
            state
                .registry
                .active()
                .and_then(|tab| state.tabs.get(&tab))
                .and_then(|t| t.focused_surface())
                .and_then(|s| s.search_overlay_cloned())
        };
        if let Some(overlay) = overlay {
            match button {
                SearchButton::Prev => overlay.click_prev(),
                SearchButton::Next => overlay.click_next(),
                SearchButton::Close => overlay.click_close(),
            }
        }
    }

    /// Whether the active window's first responder is a text-field editor — i.e.
    /// the search box is currently being edited (its native `NSTextField` field
    /// editor holds focus). The only editable field in the app is the search
    /// needle, so this is the "typing in the search box" signal. Smoke/test only.
    pub fn active_search_field_is_editing(&self) -> bool {
        let Some(window) = self.active_window() else {
            return false;
        };
        // SAFETY: main-thread AppKit accessors. `firstResponder` is a +0
        // responder or nil; `NSText` is the field-editor superclass.
        unsafe {
            let responder: *mut AnyObject = msg_send![&*window, firstResponder];
            if responder.is_null() {
                return false;
            }
            msg_send![responder, isKindOfClass: objc2::class!(NSText)]
        }
    }

    // -- splits smoke/test accessors --------------------------------------

    /// The number of panes (surfaces) in the active tab (smoke/test only).
    pub fn active_surface_count(&self) -> Option<usize> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state.tabs.get(&tab).map(|t| t.tree.len())
    }

    /// The focused surface id of the active tab (smoke/test only).
    pub fn active_focused_surface(&self) -> Option<SurfaceId> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state.tabs.get(&tab).map(|t| t.tree.focused())
    }

    /// The active tab id + every surface id in the active tab, in flatten order
    /// (smoke/test only).
    pub fn active_surfaces(&self) -> Option<(TabId, Vec<SurfaceId>)> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state.tabs.get(&tab).map(|t| (tab, t.tree.surfaces()))
    }

    /// The plain-text screen dump of a specific surface in a tab (smoke/test).
    pub fn surface_screen_text(&self, tab: TabId, surface: SurfaceId) -> Option<String> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.engine().screen_dump())
    }

    /// A specific surface's terminal view (smoke/test): the selection smoke
    /// delivers synthetic mouse events straight to the view's
    /// `mouseDown:`/`mouseDragged:`/`mouseUp:` — dispatching through
    /// `NSApplication::sendEvent` hit-testing can enter AppKit's nested
    /// window-drag tracking loop for points near the titlebar and deadlock a
    /// synthetic event stream (no real mouse-up can ever arrive).
    pub fn surface_view(&self, tab: TabId, surface: SurfaceId) -> Option<Retained<TerminalView>> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.view.clone())
    }

    /// A tab's current NSWindow title (smoke/test) — with native tabs this is
    /// also the tab's label in the tab bar.
    pub fn tab_window_title(&self, tab: TabId) -> Option<String> {
        let state = self.0.borrow();
        state.tabs.get(&tab).map(|t| t.window.title().to_string())
    }

    /// Whether a tab currently shows the bell title indicator (smoke/test).
    pub fn tab_bell_ringing(&self, tab: TabId) -> bool {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .map(|t| t.bell_ringing.get())
            .unwrap_or(false)
    }

    /// Force one pace tick (smoke/test): pump + render every pane, firing the
    /// bell drain/effects. Lets a smoke drive the bell path deterministically
    /// without waiting on the real timer.
    pub fn tick_once(&self) {
        self.tick();
    }

    /// A specific surface's current selection text (smoke/test): the engine's
    /// whitespace-trimmed selection string, `None` when nothing is selected.
    pub fn surface_selection_string(&self, tab: TabId, surface: SurfaceId) -> Option<String> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .and_then(|s| s.engine().selection_string())
    }

    /// The *window*-coordinate point at a fractional cell position of a
    /// surface's grid (smoke/test): `(col + fx, row + fy)` cells, converted
    /// from the pane view's flipped top-left point space to window base
    /// coordinates — the `locationInWindow` a synthetic mouse NSEvent needs to
    /// land on that spot through the real hit-testing path.
    pub fn surface_cell_window_point(
        &self,
        tab: TabId,
        surface: SurfaceId,
        col: f64,
        row: f64,
    ) -> Option<NSPoint> {
        let state = self.0.borrow();
        let s = state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))?;
        // Cell metrics are device pixels; view points are device px / scale.
        let scale = if s.scale > 0.0 { s.scale } else { 2.0 };
        let x_pt = col * s.font.cell_width as f64 / scale;
        let y_pt = row * s.font.cell_height as f64 / scale;
        Some(s.view.convertPoint_toView(NSPoint::new(x_pt, y_pt), None))
    }

    /// A specific surface's `(cols, rows)` grid (smoke/test) — the divider-resize
    /// smoke asserts these change when a divider moves.
    pub fn surface_grid(&self, tab: TabId, surface: SurfaceId) -> Option<(usize, usize)> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| (s.cols, s.rows))
    }

    /// Smoke/test: resize the active tab's window content by `(dw, dh)` points
    /// and re-sync geometry (as a live window resize would), returning the tab
    /// and its focused pane's new `(cols, rows)`.
    pub fn smoke_resize_active_window(&self, dw: f64, dh: f64) -> Option<(TabId, usize, usize)> {
        let (window, tab) = {
            let state = self.0.borrow();
            let tab = self.active_tab()?;
            let window = state.tabs.get(&tab)?.window.clone();
            (window, tab)
        };
        let size = window.contentView().map(|cv| cv.frame().size)?;
        window.setContentSize(NSSize::new(
            (size.width + dw).max(120.0),
            (size.height + dh).max(80.0),
        ));
        self.resync_tab_geometry(tab);
        let state = self.0.borrow();
        let (cols, rows) = state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| (s.cols, s.rows))?;
        Some((tab, cols, rows))
    }

    /// A tab's currently-shown resize-overlay text (or `None` when hidden) —
    /// the resize smoke reads this to assert the `cols ⨯ rows` HUD shows on
    /// resize and clears after its duration (smoke/test).
    pub fn tab_resize_overlay_text(&self, tab: TabId) -> Option<String> {
        self.0
            .borrow()
            .tabs
            .get(&tab)
            .and_then(|t| t.resize_overlay_text())
    }

    /// A specific surface's current OSC 9;4 progress-bar display state (or
    /// `None` when no bar is shown) — the notify-progress smoke reads this to
    /// assert the parse → drain → gate → auto-clear pipeline (smoke/test).
    pub fn surface_progress(
        &self,
        tab: TabId,
        surface: SurfaceId,
    ) -> Option<crate::progress::ProgressDisplay> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .and_then(|s| s.progress)
    }

    /// A specific surface's presented-frame coverage (max background delta) —
    /// the presented-pixel smoke reads this to confirm each pane rendered ink in
    /// its own rect (smoke/test; needs `QWERTTY_TERM_ASSERT_PRESENT`).
    pub fn surface_present_delta(&self, tab: TabId, surface: SurfaceId) -> Option<i32> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.last_present_delta)
    }

    /// Write raw bytes directly to a specific surface's PTY (smoke/test only):
    /// the isolation probe writes a distinct marker to each pane and asserts it
    /// lands only in that pane's engine.
    pub fn write_to_surface(&self, tab: TabId, surface: SurfaceId, bytes: &[u8]) {
        let state = self.0.borrow();
        if let Some(s) = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) {
            s.send_pty(bytes);
        }
    }

    /// Feed bytes straight into a surface's *engine* (parser), as if they were
    /// pty output (smoke/test only). Unlike [`Controller::write_to_surface`]
    /// (which writes to the shell's stdin and waits for the async round-trip),
    /// this fills the terminal/scrollback synchronously — used by the
    /// scrollback-isolation probe so the offset is deterministic.
    pub fn feed_surface_output(&self, tab: TabId, surface: SurfaceId, bytes: &[u8]) {
        let state = self.0.borrow();
        if let Some(s) = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) {
            s.engine().write(bytes);
        }
    }

    /// Drain a surface's engine reply queue (DSR/DA/CPR/title/color replies
    /// destined for the pty). Smoke/test only — the window-chrome smoke feeds a
    /// query sequence and asserts on (or on the absence of) the reply to verify
    /// a VT config toggle reached the engine.
    pub fn take_surface_reply(&self, tab: TabId, surface: SurfaceId) -> Vec<u8> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.engine().take_output())
            .unwrap_or_default()
    }

    /// A surface's current frame as BGRA pixels with its width, and the size of
    /// its cells (smoke/test only).
    fn surface_frame(&self, tab: TabId, surface: SurfaceId) -> Option<(Vec<u8>, usize, u32, u32)> {
        let mut state = self.0.borrow_mut();
        let s = state.tabs.get_mut(&tab)?.surfaces.get_mut(&surface)?;
        let render = s.render.as_mut()?;
        let pixels = render.draw_frame().ok()?;
        let (width, _) = render.screen_size();
        Some((pixels, width, s.font.cell_width, s.font.cell_height))
    }

    /// Poison a surface's engine lock (smoke/test only) by spawning a thread that
    /// panics while holding it — reproducing the field-observed cascade where the
    /// io-reader/parse thread crashes mid-lock. The controller must survive: the
    /// next [`Controller::tick`] observes the poison, marks the surface dead,
    /// shuts its io down, and banners it, while every other pane keeps working.
    pub fn poison_surface_engine(&self, tab: TabId, surface: SurfaceId) {
        let engine = {
            let state = self.0.borrow();
            state
                .tabs
                .get(&tab)
                .and_then(|t| t.surfaces.get(&surface))
                .map(|s| Arc::clone(&s.engine))
        };
        if let Some(engine) = engine {
            let handle = std::thread::spawn(move || {
                let _guard = engine.lock().expect("engine lock");
                panic!("smoke: simulated parse-thread crash holding the engine lock");
            });
            // Join so the poison is in place before we return (the thread panics).
            let _ = handle.join();
        }
    }

    /// Whether a surface has been marked poison-dead (smoke/test only).
    pub fn surface_is_dead(&self, tab: TabId, surface: SurfaceId) -> Option<bool> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.is_dead())
    }

    /// The active tab's divider paths in layout order (smoke/test only) — the
    /// divider-resize smoke picks one to drag.
    pub fn active_divider_paths(&self) -> Vec<Vec<bool>> {
        let state = self.0.borrow();
        let Some(tab) = state.registry.active() else {
            return Vec::new();
        };
        let Some(t) = state.tabs.get(&tab) else {
            return Vec::new();
        };
        let scale = t.window.backingScaleFactor();
        let bounds = t.container.bounds();
        let container_px = crate::splits::Rect::new(
            0.0,
            0.0,
            bounds.size.width * scale,
            bounds.size.height * scale,
        );
        let divider_px = (DIVIDER_THICKNESS_PT * scale).round();
        t.tree
            .layout(container_px, divider_px)
            .dividers
            .into_iter()
            .map(|d| d.path)
            .collect()
    }

    /// Move the split at `path` in the active tab to `ratio` (smoke/test only):
    /// a deterministic stand-in for a pointer divider drag that then re-lays-out
    /// both adjacent panes (engine + PTY resize).
    pub fn set_active_split_ratio(&self, path: &[bool], ratio: f64) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let Some(tab) = state.registry.active() else {
            return;
        };
        if let Some(t) = state.tabs.get_mut(&tab) {
            t.tree.set_ratio(path, ratio);
            t.relayout(controller_ptr, tab, mtm);
        }
    }

    /// A surface's most-recent presented-frame mean luma (smoke/test only) —
    /// the dimming smoke asserts an unfocused pane's luma sits below its focused
    /// baseline. Needs `QWERTTY_TERM_ASSERT_PRESENT` (capture on).
    pub fn surface_present_luma(&self, tab: TabId, surface: SurfaceId) -> Option<f64> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.last_present_luma)
    }

    /// Whether a surface's view is hidden (smoke/test only) — a zoomed tab hides
    /// every non-zoomed pane.
    pub fn surface_is_hidden(&self, tab: TabId, surface: SurfaceId) -> Option<bool> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.view.isHidden())
    }

    /// The active tab's zoomed surface, if any (smoke/test only).
    pub fn active_zoomed_surface(&self) -> Option<SurfaceId> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state.tabs.get(&tab).and_then(|t| t.tree.zoomed())
    }

    /// The pixel rect of a surface within its tab (device pixels) — the zoom
    /// smoke asserts a zoomed pane fills the whole container (smoke/test only).
    pub fn surface_rect(&self, tab: TabId, surface: SurfaceId) -> Option<crate::splits::Rect> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.rect)
    }

    /// The active tab's whole container rect in device pixels (smoke/test only).
    pub fn active_container_rect(&self) -> Option<crate::splits::Rect> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        let t = state.tabs.get(&tab)?;
        let scale = t.window.backingScaleFactor();
        let bounds = t.container.bounds();
        Some(crate::splits::Rect::new(
            0.0,
            0.0,
            bounds.size.width * scale,
            bounds.size.height * scale,
        ))
    }

    /// Snapshot the active tab's window/view/tab-group geometry (smoke/test
    /// only). The field the "spurious top band" bug lives in: if the terminal
    /// view does not fill `contentLayoutRect` exactly, the exposed slice is
    /// window chrome (the dark band). `None` if there is no active tab.
    pub fn active_geometry(&self) -> Option<WindowGeometry> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        let t = state.tabs.get(&tab)?;
        let s = t.focused_surface()?;
        let surface_px =
            crate::geometry::pixel_size(s.cols, s.rows, s.font.cell_width, s.font.cell_height);
        Some(WindowGeometry::probe(
            &t.window,
            &s.view,
            surface_px,
            s.default_bg,
        ))
    }

    /// The active window's 1-based position in its native tab group's visual
    /// order, plus the tab count (smoke/test only). `None` if there is no active
    /// tab. The tab-keys smoke asserts on this after each chord.
    pub fn active_visual_index(&self) -> Option<(usize, usize)> {
        let window = self.active_window()?;
        match window.tabGroup() {
            Some(group) => {
                let windows: Vec<Retained<NSWindow>> = group.windows().iter().collect();
                let count = windows.len();
                let selected = group.selectedWindow().unwrap_or_else(|| window.clone());
                let idx = windows.iter().position(|w| *w == selected).unwrap_or(0);
                Some((idx + 1, count))
            }
            None => Some((1, 1)),
        }
    }

    /// This pane's current scrollback viewport offset in rows up from the
    /// bottom (0 = live active area). Smoke/test only.
    pub fn surface_scrollback_offset(&self, tab: TabId, surface: SurfaceId) -> Option<usize> {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.scrollback_offset)
    }

    /// Whether the active tab's window is marked restorable — the observable
    /// effect of `window-save-state` (smoke/test).
    pub fn active_window_is_restorable(&self) -> Option<bool> {
        let state = self.0.borrow();
        let tab = self.active_tab()?;
        Some(state.tabs.get(&tab)?.window.isRestorable())
    }

    /// The configured initial window size in cells (`window-width`/`-height`),
    /// or `None` when unset (smoke/test).
    pub fn configured_initial_cells(&self) -> Option<(u32, u32)> {
        self.0.borrow().initial_window_cells
    }

    /// The last desktop notification actually delivered (post-throttle), for
    /// the windowed smoke to assert on (smoke/test).
    pub fn last_delivered_notification(&self) -> Option<(String, String)> {
        self.0.borrow().last_delivered_notification.borrow().clone()
    }

    /// Select `n` cells on row 0 of `surface` (smoke/test), so tests can create
    /// a selection without driving mouse events.
    pub fn smoke_select_row0(&self, tab: TabId, surface: SurfaceId, n: usize) {
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            let mut engine = s.engine();
            engine.select_screen_points((0, 0), (n.saturating_sub(1), 0), false);
        }
    }

    /// Smoke/test hook: force the next close-confirmation modal to a fixed
    /// answer (`Some(true)` = Close, `Some(false)` = Cancel) instead of showing
    /// the alert. `None` restores normal modal behavior.
    pub fn set_close_confirm_hook(&self, answer: Option<bool>) {
        self.0.borrow_mut().close_confirm_hook = answer;
    }

    /// Smoke/test: run the full close-confirmation decision for a surface
    /// (needs-confirm predicate + the modal, short-circuited by the close hook)
    /// **without** actually closing it. Returns whether the close would proceed.
    pub fn would_confirm_close_surface(&self, tab: TabId, surface: SurfaceId) -> bool {
        self.confirm_close_surface(tab, surface)
    }

    /// tmux lifecycle smoke (`QWERTTY_TERM_SMOKE_TMUXLIFE`). Drives the app's
    /// *own* actions against a real `tmux -CC` — the same entry points Cmd-T and
    /// a tab close use — dumping observable state between steps.
    ///
    /// This exists because the tmux lifecycle bugs only reproduce through real
    /// GUI interaction: the model-level test (`tests/tmux_real.rs`) drives the
    /// Viewer/session directly and so cannot see the native tab layer, and an
    /// external `tmux new-window` doesn't exercise the app's own command queue
    /// and focus sync the way Cmd-T does. Steps are timer-chained because every
    /// tmux action round-trips through the control pty asynchronously.
    pub(super) fn run_tmuxlife_smoke(&self) -> bool {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static STEP: AtomicUsize = AtomicUsize::new(0);
        let step = STEP.fetch_add(1, Ordering::Relaxed);
        // `QWERTTY_TERM_SMOKE_TMUXLIFE=closeall` runs the "close every tmux tab"
        // scenario instead: the user closed their way out of tmux, so the control
        // surface must come back *usable* and `tmux -CC` must actually exit.
        match std::env::var("QWERTTY_TERM_SMOKE_TMUXLIFE").as_deref() {
            Ok("closeall") => return self.run_tmuxlife_closeall(step),
            Ok("program") => return self.run_tmuxlife_program(step),
            _ => {}
        }
        match step {
            0 => {
                self.dump_tmux_state("1: after `tmux -CC` settled");
                // Cmd-T equivalent, through the very same entry point.
                if let Some(active) = self.active_tab() {
                    eprintln!("TMUXLIFE action: new_tab_in({}) [Cmd-T]", active.0);
                    self.new_tab_in(active);
                } else {
                    eprintln!("TMUXLIFE FAIL: no active tab for Cmd-T");
                }
            }
            1 => {
                self.dump_tmux_state("2: after Cmd-T");
                // Close the most recently created tmux-managed tab — what the
                // user does when they close the tab Cmd-T just opened.
                let target = {
                    let state = self.0.borrow();
                    let mut managed: Vec<TabId> = state
                        .tabs
                        .iter()
                        .filter(|(_, t)| t.surfaces.values().any(|s| s.display_source().is_some()))
                        .map(|(id, _)| *id)
                        .collect();
                    managed.sort_by_key(|t| t.0);
                    managed.last().copied()
                };
                match target {
                    Some(tab) => {
                        eprintln!(
                            "TMUXLIFE action: close_tab_confirmed({}) [close 2nd tab]",
                            tab.0
                        );
                        self.close_tab_confirmed(tab);
                    }
                    None => eprintln!("TMUXLIFE FAIL: no tmux-managed tab to close"),
                }
            }
            _ => {
                self.dump_tmux_state("3: after closing the second tab");
                // Assert the invariants that were actually broken in the field.
                let (tmux_tabs, control_visible, survivor_has_text) = {
                    let state = self.0.borrow();
                    let managed: Vec<&Tab> = state
                        .tabs
                        .values()
                        .filter(|t| t.surfaces.values().any(|s| s.display_source().is_some()))
                        .collect();
                    let control_visible = state.tabs.values().any(|t| {
                        !t.surfaces.values().any(|s| s.display_source().is_some())
                            && t.surfaces.values().any(|s| s.tmux_session().is_some())
                            && t.window.isVisible()
                    });
                    let has_text = managed.iter().any(|t| {
                        t.surfaces.keys().any(|sid| {
                            state
                                .tabs
                                .values()
                                .filter_map(|c| c.surfaces.values().find_map(|s| s.tmux_session()))
                                .any(|sess| {
                                    sess.pane_terminal(*sid)
                                        .is_some_and(|pt| !pt.plain_string().trim().is_empty())
                                })
                        })
                    });
                    (managed.len(), control_visible, has_text)
                };
                if tmux_tabs != 1 {
                    tmuxlife_fail(format!(
                        "expected exactly 1 surviving tmux tab after closing the \
                         second, found {tmux_tabs} — closing one tab must not tear \
                         down the others"
                    ));
                }
                if control_visible {
                    tmuxlife_fail(
                        "the raw `tmux -CC` control tab is on screen while a tmux \
                         window tab still exists. AppKit surfaces a sibling tab when \
                         one closes, so the control tab must be re-hidden — otherwise \
                         the user is left looking at the control surface (grid \
                         painting suppressed: stale text, no prompt) instead of their \
                         shell"
                            .to_string(),
                    );
                }
                if !survivor_has_text {
                    tmuxlife_fail(
                        "the surviving tmux tab's pane terminal is empty — it should \
                         still show the shell prompt"
                            .to_string(),
                    );
                }
                eprintln!("TMUXLIFE ok: 1 tmux tab survived, control tab hidden, pane has content");
                std::process::exit(0);
            }
        }
        // Chain the next step once tmux has round-tripped.
        true
    }

    /// `program` scenario: the pane runs a program that waits for a line, then shows a blue Kitty
    /// image of 4x2 cells at the top left and copies "hello" with OSC 52.
    fn run_tmuxlife_program(&self, step: usize) -> bool {
        let pane = {
            let state = self.0.borrow();
            state.tabs.iter().find_map(|(tab, t)| {
                let pane = t
                    .surfaces
                    .iter()
                    .find(|(_, s)| s.display_source().is_some());
                pane.map(|(surface, _)| (*tab, *surface))
            })
        };
        let Some((tab, surface)) = pane else {
            tmuxlife_fail("no tmux pane".to_string());
        };
        if step == 0 {
            let mut state = self.0.borrow_mut();
            let source = state.tabs[&tab].surfaces[&surface].display_source();
            if let Some(source) = source {
                self.route_keys_to_tmux(&mut state, source, surface, b"\r");
            }
            return true;
        }
        let Some((pixels, width, cw, ch)) = self.surface_frame(tab, surface) else {
            tmuxlife_fail("the tmux pane has no frame".to_string());
        };
        let blue =
            crate::smoke::color_bounds(&pixels, width, |r, g, b| b > 200 && r < 90 && g < 90);
        let expected = Some((0, 0, 4 * cw as usize, 2 * ch as usize));
        if blue != expected {
            tmuxlife_fail(format!(
                "the image in the tmux pane is at {blue:?}, expected {expected:?}"
            ));
        }
        if crate::clipboard::read().as_deref() != Some("hello") {
            tmuxlife_fail("the program in the tmux pane did not copy its text".to_string());
        }
        eprintln!("TMUXLIFE ok: a program in a tmux pane shows an image and copies text");
        std::process::exit(0);
    }

    /// The visible text of the control surface (the one that ran `tmux -CC`),
    /// or of the sole remaining non-display surface once the session is gone.
    fn control_surface_text(&self) -> String {
        let state = self.0.borrow();
        state
            .tabs
            .values()
            .flat_map(|t| t.surfaces.values())
            .find(|s| s.display_source().is_none())
            .map(|s| s.engine().plain_string())
            .unwrap_or_default()
    }

    /// `closeall` scenario: close every tmux tab and check we land somewhere
    /// usable. Reported symptom: "closing the tabs gets back to tmux -CC with no
    /// control — doesn't close out tmux".
    fn run_tmuxlife_closeall(&self, step: usize) -> bool {
        match step {
            0 => {
                self.dump_tmux_state("1: after `tmux -CC` settled");
                *CONTROL_TEXT_BEFORE.lock().expect("control text") = self.control_surface_text();
                let target = {
                    let state = self.0.borrow();
                    state
                        .tabs
                        .iter()
                        .find(|(_, t)| t.surfaces.values().any(|s| s.display_source().is_some()))
                        .map(|(id, _)| *id)
                };
                match target {
                    Some(tab) => {
                        eprintln!(
                            "TMUXLIFE action: close_tab_confirmed({}) [close the only tmux tab]",
                            tab.0
                        );
                        self.close_tab_confirmed(tab);
                    }
                    None => tmuxlife_fail("no tmux tab to close".to_string()),
                }
                true
            }
            1 => {
                // Give tmux time to process the kill + our detach.
                self.dump_tmux_state("2: just after closing the last tmux tab");
                true
            }
            _ => {
                self.dump_tmux_state("3: settled after closing every tmux tab");
                let (control_visible, control_suppressed, tmux_alive) = {
                    let state = self.0.borrow();
                    let mut visible = false;
                    let mut suppressed = false;
                    let mut alive = false;
                    for t in state.tabs.values() {
                        for s in t.surfaces.values() {
                            if s.tmux_session().is_some() {
                                alive = true;
                            }
                        }
                        let is_control = t.surfaces.values().any(|s| s.display_source().is_none());
                        if is_control && t.window.isVisible() {
                            visible = true;
                            suppressed = t
                                .surfaces
                                .values()
                                .any(|s| s.engine().tmux_suppress_print());
                        }
                    }
                    (visible, suppressed, alive)
                };
                eprintln!(
                    "TMUXLIFE closeall: control_visible={control_visible} \
                     control_suppressed={control_suppressed} tmux_session_alive={tmux_alive}"
                );
                if !control_visible {
                    tmuxlife_fail(
                        "no visible window left after closing every tmux tab — the \
                         control surface must be restored (I1: never-empty window)"
                            .to_string(),
                    );
                }
                if control_suppressed {
                    tmuxlife_fail(
                        "the restored control surface still has grid painting \
                         suppressed, so it renders nothing as the user types — \
                         'back to tmux -CC with no control'"
                            .to_string(),
                    );
                }
                // The shell that launched `tmux -CC` owns the pty again and
                // should have prompted. If its output never landed, the user is
                // staring at a window frozen on pre-tmux text — the reported
                // "no prompt in the remaining window".
                let before = CONTROL_TEXT_BEFORE.lock().expect("control text").clone();
                let after = self.control_surface_text();
                if after.trim() == before.trim() {
                    tmuxlife_fail(format!(
                        "the control surface never repainted after tmux exited — it \
                         still shows exactly the pre-tmux text, so the shell's prompt \
                         was swallowed (grid painting must be re-enabled the moment \
                         control mode ends, not when the app gets round to draining \
                         the notification). text={after:?}"
                    ));
                }
                eprintln!(
                    "TMUXLIFE ok: control surface restored, painting, and the shell repainted"
                );
                std::process::exit(0);
            }
        }
    }

    /// Print the observable tmux/tab state: every tab, whether it mirrors a tmux
    /// window, and the *visible text* of each pane — for a display pane that is
    /// the Viewer-owned pane `Terminal` it actually renders, not its own (empty)
    /// engine. Used by the tmux lifecycle smoke so a headless run can see what a
    /// human would see (e.g. "is there a shell prompt in the surviving tab?"),
    /// rather than inferring it from tab counts.
    pub fn dump_tmux_state(&self, label: &str) {
        let state = self.0.borrow();
        let active = state.registry.active();
        eprintln!(
            "=== TMUXSTATE {label} === tabs={} active={:?}",
            state.tabs.len(),
            active.map(|t| t.0)
        );
        let mut ids: Vec<TabId> = state.tabs.keys().copied().collect();
        ids.sort_by_key(|t| t.0);
        for tid in ids {
            let Some(t) = state.tabs.get(&tid) else {
                continue;
            };
            let managed = t.surfaces.values().any(|s| s.display_source().is_some());
            let visible = t.window.isVisible();
            eprintln!(
                "  tab {} tmux_managed={} visible={} surfaces={}",
                tid.0,
                managed,
                visible,
                t.surfaces.len()
            );
            let mut sids: Vec<SurfaceId> = t.surfaces.keys().copied().collect();
            sids.sort_by_key(|s| s.0);
            for sid in sids {
                let Some(surface) = t.surfaces.get(&sid) else {
                    continue;
                };
                // A display pane renders a foreign terminal; read *that*, since
                // its own engine is intentionally empty.
                let text = match surface.display_source() {
                    Some(src) => state
                        .tabs
                        .get(&src.control_tab)
                        .and_then(|ct| ct.surfaces.get(&src.control_surface))
                        .and_then(|cs| cs.tmux_session())
                        .and_then(|sess| sess.pane_terminal(sid))
                        .map(|t| t.plain_string())
                        .unwrap_or_else(|| "<no pane terminal>".to_string()),
                    None => surface.engine().plain_string(),
                };
                let last: Vec<&str> = text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .rev()
                    .take(2)
                    .collect();
                let tail: Vec<String> = last
                    .into_iter()
                    .rev()
                    .map(|l| l.trim_end().to_string())
                    .collect();
                eprintln!(
                    "    surface {} display={} tail={:?}",
                    sid.0,
                    surface.display_source().is_some(),
                    tail
                );
            }
        }
    }
}

/// Phase-1→phase-2 handoff for the splits smoke: the tab under test and each
/// pane's `(SurfaceId, unique marker)`.
pub(super) type SplitsSmokeState = (TabId, Vec<(SurfaceId, String)>);

impl AppDelegate {
    /// Schedule the synthetic-input smoke: give the shell ~700 ms to draw its
    /// prompt, then send the scripted keystrokes (a follow-on timer reads the
    /// result and exits).
    pub(super) fn schedule_type_smoke(&self) {
        let target: &AnyObject = self.as_ref();
        // SAFETY: the delegate outlives the timer; the selector is implemented
        // on this class; main-thread call.
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.7,
                target,
                sel!(ghosttyTypeSmokeSend:),
                None,
                false,
            );
        }
    }

    /// Deliver each character of the smoke script as a synthetic `keyDown`
    /// `NSEvent` through the real AppKit responder chain (`app.sendEvent`), so
    /// the whole window input path — first responder, `keyDown:`,
    /// `interpretKeyEvents`, `insertText`/encode, PTY write — is exercised
    /// exactly as a human keystroke would be. Then schedule the assertion for
    /// ~900 ms out to let the shell round-trip.
    pub(super) fn run_type_smoke(&self) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        let controller = &self.ivars().controller;

        // The regression this smoke guards is that a terminal-launched build
        // never became frontmost, leaving no key window and no responder to
        // receive keystrokes. So drive the OS *key* window — the exact target a
        // real keystroke would hit. If activation is broken again, there is no
        // key window and the assertion below fails, which is precisely the
        // point. Fall back to the active tab's window only if a key window is
        // somehow absent, so the harness still delivers something to assert on.
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);

        let script = self.ivars().smoke_type.borrow().clone();
        for ch in script.chars() {
            let (keycode, chars) = synth_key_for_char(ch);
            let ns_chars = NSString::from_str(&chars);
            // SAFETY: constructing a standard keyDown NSEvent via the class
            // method; all pointers valid, context nil. Then dispatch it through
            // the app like a real event.
            unsafe {
                let cls = objc2::class!(NSEvent);
                let event: Option<Retained<objc2_app_kit::NSEvent>> = msg_send![
                    cls,
                    keyEventWithType: NSEventType::KeyDown,
                    location: NSPoint::new(0.0, 0.0),
                    modifierFlags: NSEventModifierFlags::empty(),
                    timestamp: 0.0_f64,
                    windowNumber: win_num,
                    context: std::ptr::null::<AnyObject>(),
                    characters: &*ns_chars,
                    charactersIgnoringModifiers: &*ns_chars,
                    isARepeat: false,
                    keyCode: keycode,
                ];
                if let Some(event) = event {
                    app.sendEvent(&event);
                }
            }
        }

        // Schedule the assertion.
        let target: &AnyObject = self.as_ref();
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.9,
                target,
                sel!(ghosttyTypeSmokeCheck:),
                None,
                false,
            );
        }
    }

    /// Read the active tab's engine screen and assert the smoke marker appeared
    /// (proof the keystroke reached the shell and its output rendered back).
    /// Exits the process `0` on success, `1` on failure.
    pub(super) fn finish_type_smoke(&self) {
        let controller = &self.ivars().controller;
        let script = self.ivars().smoke_type.borrow().clone();
        let marker = smoke_marker(&script);
        let screen = controller.active_screen_text().unwrap_or_default();

        let occurrences = screen.matches(&marker).count();
        // The command line itself echoes the marker once; running it prints it
        // again. We require at least one occurrence (the echo) as proof the
        // keystrokes reached the PTY and rendered; two means the command also
        // ran. Either way, zero means typing was completely dead.
        if occurrences < 1 {
            eprintln!(
                "FAIL: synthetic-input smoke — marker '{marker}' not found; \
                 typing produced no output.\n----- screen -----\n{screen}\n------------------"
            );
            std::process::exit(1);
        }

        // Presented-pixel assertion (the gap the engine-text-only check missed):
        // when capture is enabled, require that the frame actually attached to
        // the CoreAnimation layer contains real glyph coverage — not just that
        // the engine's text buffer does. This is what catches the "window shows
        // only the theme background, zero glyphs" bug (presentation geometry /
        // never-re-presenting), which the old assertion sailed past because it
        // read the engine, never the screen.
        if std::env::var_os("QWERTTY_TERM_ASSERT_PRESENT").is_some() {
            // 40 matches the offscreen smoke's coverage floor: a blank clear
            // leaves max-delta ~0; a single rasterized glyph pushes it well
            // past this.
            const COVERAGE_FLOOR: i32 = 40;
            let delta = self.ivars().controller.active_present_delta().unwrap_or(0);
            if delta <= COVERAGE_FLOOR {
                eprintln!(
                    "FAIL: presented-frame smoke — the marker reached the engine \
                     (found {occurrences}x) but the PRESENTED frame is blank \
                     (max background delta {delta} <= {COVERAGE_FLOOR}). The layer \
                     is showing only the background: presentation geometry \
                     (contentsScale) or re-present path is broken."
                );
                std::process::exit(1);
            }
            println!(
                "OK: synthetic-input + presented-pixel smoke — marker '{marker}' \
                 found {occurrences}x in engine AND presented frame has glyph \
                 coverage (max background delta {delta})"
            );
            std::process::exit(0);
        }

        println!("OK: synthetic-input smoke — marker '{marker}' found {occurrences}x in screen");
        std::process::exit(0);
    }

    /// Schedule the geometry smoke: give the first window a beat to lay out on a
    /// screen (backing scale + content layout settle), then run phase 1.
    pub(super) fn schedule_geometry_smoke(&self) {
        self.schedule_selector(0.5, sel!(ghosttyGeomSmokeOneTab:));
    }

    /// Geometry smoke phase 1 — the reported bug's state: a single tab. Assert
    /// the tab bar is hidden and the terminal view fills the content-layout
    /// rect (no exposed chrome band). Then open a second tab and hand off to
    /// phase 2 after AppKit has shown the tab bar and re-laid-out.
    pub(super) fn geometry_smoke_one_tab(&self) {
        let controller = &self.ivars().controller;
        let Some(geom) = controller.active_geometry() else {
            eprintln!("FAIL: geometry smoke — no active tab at phase 1");
            std::process::exit(1);
        };
        geom.log("1-tab");

        let mut failed = false;
        if geom.tab_bar_visible {
            eprintln!(
                "FAIL: geometry smoke — tab bar is VISIBLE with a single tab \
                 (tab_count={}). The dark band under the titlebar is the native \
                 tab strip showing when it shouldn't.",
                geom.tab_count
            );
            failed = true;
        }
        if geom.has_toolbar {
            eprintln!(
                "FAIL: geometry smoke — window has an unexpected NSToolbar; its \
                 height is exposed as a band under the titlebar."
            );
            failed = true;
        }
        // The view must cover the full un-obscured content height. Allow a
        // sub-pixel rounding slack; the reported band was ~25px, far above it.
        const BAND_SLACK_PT: f64 = 1.0;
        if geom.top_band_points() > BAND_SLACK_PT {
            eprintln!(
                "FAIL: geometry smoke — the terminal view does not fill the \
                 content-layout rect at 1 tab: a {:.1}pt band of window chrome \
                 is exposed above/below the terminal (content_layout={:.1}h, \
                 view={:.1}h).",
                geom.top_band_points(),
                geom.content_layout.height,
                geom.view_frame.size.height,
            );
            failed = true;
        }
        // The band-fix assertions: whatever sub-cell remainder the grid fit
        // leaves (it lives in *our surface layer*, not window chrome), it must be
        // (a) painted the terminal background so it is seamless, and (b) pinned to
        // the bottom edge (not shown as a band under the titlebar). These are the
        // two changes that actually kill the reported band; the window-layout
        // asserts above only prove the *chrome* was already correct.
        if !geom.bg_matches_terminal {
            eprintln!(
                "FAIL: geometry smoke — the window background does not match the \
                 terminal background, so the sub-cell remainder strip \
                 ({:.1}pt of layer the surface can't cover) would show as a \
                 chrome-grey band. Set the window background to the terminal bg.",
                geom.surface_gap_points(),
            );
            failed = true;
        }
        if !geom.gravity_pins_visual_top {
            eprintln!(
                "FAIL: geometry smoke — the host layer's contentsGravity does not \
                 pin the surface to the visual top; under the flipped view this \
                 leaves the {:.1}pt sub-cell remainder as a band directly under \
                 the titlebar (the reported bug).",
                geom.surface_gap_points(),
            );
            failed = true;
        }
        if failed {
            std::process::exit(1);
        }

        // Transition: open a second tab in the same window group.
        if let Some(active) = controller.active_tab() {
            controller.new_tab_in(active);
        }
        // Let AppKit show the tab bar and re-lay-out before phase 2.
        self.schedule_selector(0.5, sel!(ghosttyGeomSmokeTwoTabs:));
    }

    /// Geometry smoke phase 2 — two tabs: the native tab bar must now be
    /// visible, and the view must fill the *reduced* content-layout rect (the
    /// content shrinks to make room for the bar, and the terminal must follow).
    pub(super) fn geometry_smoke_two_tabs(&self) {
        let controller = &self.ivars().controller;
        let Some(geom) = controller.active_geometry() else {
            eprintln!("FAIL: geometry smoke — no active tab at phase 2");
            std::process::exit(1);
        };
        geom.log("2-tab");

        let mut failed = false;
        if geom.tab_count < 2 {
            eprintln!(
                "FAIL: geometry smoke — expected 2 tabs in the group, saw {}.",
                geom.tab_count
            );
            failed = true;
        }
        if !geom.tab_bar_visible {
            eprintln!(
                "FAIL: geometry smoke — tab bar is NOT visible with 2 tabs; the \
                 native tab strip should appear."
            );
            failed = true;
        }
        // Even with the tab bar taking a slice, the view must fill whatever
        // content-layout rect remains — no band on either side of the terminal.
        const BAND_SLACK_PT: f64 = 1.0;
        if geom.top_band_points() > BAND_SLACK_PT {
            eprintln!(
                "FAIL: geometry smoke — with the tab bar visible the view does \
                 not fill the reduced content-layout rect: {:.1}pt uncovered \
                 (content_layout={:.1}h, view={:.1}h).",
                geom.top_band_points(),
                geom.content_layout.height,
                geom.view_frame.size.height,
            );
            failed = true;
        }
        if failed {
            std::process::exit(1);
        }

        // Transition back: close the active (second) tab.
        if let Some(active) = controller.active_tab() {
            controller.close_tab(active);
        }
        self.schedule_selector(0.5, sel!(ghosttyGeomSmokeClosed:));
    }

    /// Geometry smoke phase 3 — back to a single tab after Cmd-W: the tab bar
    /// must be hidden again and the view must re-expand to fill the restored
    /// (larger) content-layout rect. Exits 0 on success.
    pub(super) fn geometry_smoke_closed(&self) {
        let controller = &self.ivars().controller;
        let Some(geom) = controller.active_geometry() else {
            eprintln!("FAIL: geometry smoke — no active tab at phase 3");
            std::process::exit(1);
        };
        geom.log("closed-back-to-1");

        let mut failed = false;
        if geom.tab_bar_visible {
            eprintln!(
                "FAIL: geometry smoke — tab bar still visible after closing back \
                 to a single tab (tab_count={}).",
                geom.tab_count
            );
            failed = true;
        }
        const BAND_SLACK_PT: f64 = 1.0;
        if geom.top_band_points() > BAND_SLACK_PT {
            eprintln!(
                "FAIL: geometry smoke — after the tab bar hid, the view did not \
                 re-expand to fill the content-layout rect: {:.1}pt uncovered.",
                geom.top_band_points(),
            );
            failed = true;
        }
        if failed {
            std::process::exit(1);
        }

        println!(
            "OK: tab-strip geometry smoke — 1 tab has no chrome band (tab bar \
             hidden, view fills content-layout), 2 tabs show the bar with the \
             view filling the reduced rect, and closing back to 1 tab hides the \
             bar and re-expands the view."
        );
        std::process::exit(0);
    }

    /// Schedule the tab-keys smoke: give the first window a beat to settle on a
    /// screen, then run the whole chord sequence in one shot.
    pub(super) fn schedule_tabkeys_smoke(&self) {
        self.schedule_selector(0.5, sel!(ghosttyTabKeysSmoke:));
    }

    /// Tab-navigation keybind smoke. Opens 3 tabs, drives the built-in chords as
    /// real synthetic `performKeyEquivalent:` events through the active view, and
    /// asserts the active-tab (1-based visual) index after each. Also runs the
    /// pty-encoding regression: the tab chords are *consumed* by
    /// `performKeyEquivalent:` (return `true` → never reach the encoder), while
    /// plain Tab, Shift+Tab, and Ctrl+I are *not* (return `false` → fall through
    /// to `keyDown:` → the encoder, which still emits their exact bytes). Exits
    /// 0 on success, 1 on the first failed assertion.
    pub(super) fn run_tabkeys_smoke(&self) {
        let controller = &self.ivars().controller;
        let mtm = self.mtm();
        // Alias the free `!`-returning failure fn so the call sites read cleanly.
        let fail = tabkeys_fail;

        // --- Open two more tabs so the group has 3 (the first already exists). ---
        for _ in 0..2 {
            if let Some(active) = controller.active_tab() {
                controller.new_tab_in(active);
            }
        }
        // A freshly opened tab is the active/selected one → index 3 of 3.
        let (idx, count) = controller
            .active_visual_index()
            .unwrap_or_else(|| fail("no active tab after opening 3".into()));
        if count != 3 {
            fail(format!("expected 3 tabs, saw {count}"));
        }
        if idx != 3 {
            fail(format!("newest tab should be selected (3), saw {idx}"));
        }

        // --- ctrl+tab cycles 1→2→3→1 (wrapping). We start at 3, so one ctrl+tab
        // wraps to 1, then 2, then 3. Drive as real synthetic events through the
        // view's performKeyEquivalent so interception is exercised, not asserted. ---
        // Move to tab 1 first via cmd+1 so the cycle assertion starts from a
        // known point.
        Self::send_key_equiv(controller, mtm, KEYCODE_1, TAB_MOD_CMD);
        Self::expect_index(controller, 1, "cmd+1 → tab 1");

        Self::send_key_equiv(controller, mtm, KEYCODE_TAB, TAB_MOD_CTRL);
        Self::expect_index(controller, 2, "ctrl+tab 1→2");
        Self::send_key_equiv(controller, mtm, KEYCODE_TAB, TAB_MOD_CTRL);
        Self::expect_index(controller, 3, "ctrl+tab 2→3");
        Self::send_key_equiv(controller, mtm, KEYCODE_TAB, TAB_MOD_CTRL);
        Self::expect_index(controller, 1, "ctrl+tab 3→1 (wrap)");

        // --- ctrl+shift+tab reverses: 1→3→2→1 (wrapping backward). ---
        Self::send_key_equiv(controller, mtm, KEYCODE_TAB, TAB_MOD_CTRL_SHIFT);
        Self::expect_index(controller, 3, "ctrl+shift+tab 1→3 (wrap back)");
        Self::send_key_equiv(controller, mtm, KEYCODE_TAB, TAB_MOD_CTRL_SHIFT);
        Self::expect_index(controller, 2, "ctrl+shift+tab 3→2");

        // --- cmd+3 selects the third tab; cmd+9 selects the last. ---
        Self::send_key_equiv(controller, mtm, KEYCODE_3, TAB_MOD_CMD);
        Self::expect_index(controller, 3, "cmd+3 → tab 3");
        Self::send_key_equiv(controller, mtm, KEYCODE_1, TAB_MOD_CMD);
        Self::expect_index(controller, 1, "cmd+1 → tab 1");
        Self::send_key_equiv(controller, mtm, KEYCODE_9, TAB_MOD_CMD);
        Self::expect_index(controller, 3, "cmd+9 → last tab (3)");

        // --- cmd+5 (beyond the 3 tabs) clamps to the last tab (upstream min). ---
        Self::send_key_equiv(controller, mtm, KEYCODE_1, TAB_MOD_CMD);
        Self::expect_index(controller, 1, "cmd+1 → tab 1 (reset)");
        Self::send_key_equiv(controller, mtm, KEYCODE_5, TAB_MOD_CMD);
        Self::expect_index(controller, 3, "cmd+5 clamps to last (3)");

        // --- Interception / pty-encoding regression on the ACTIVE view. ---
        // Tab chords must be consumed by performKeyEquivalent (return true), so
        // they never reach keyDown → the encoder → the pty.
        let view = controller
            .active_view()
            .unwrap_or_else(|| fail("no active view for interception check".into()));
        let consumed_ctrl_tab = Self::perform_on_view(&view, mtm, KEYCODE_TAB, TAB_MOD_CTRL, "");
        if !consumed_ctrl_tab {
            fail("ctrl+tab was NOT consumed by performKeyEquivalent (would reach the pty)".into());
        }
        let consumed_ctrl_shift_tab =
            Self::perform_on_view(&view, mtm, KEYCODE_TAB, TAB_MOD_CTRL_SHIFT, "");
        if !consumed_ctrl_shift_tab {
            fail("ctrl+shift+tab was NOT consumed by performKeyEquivalent".into());
        }
        let consumed_cmd_3 = Self::perform_on_view(&view, mtm, KEYCODE_3, TAB_MOD_CMD, "");
        if !consumed_cmd_3 {
            fail("cmd+3 was NOT consumed by performKeyEquivalent".into());
        }

        // Plain Tab, Shift+Tab, and Ctrl+I must NOT be consumed — they fall
        // through to keyDown → the encoder. (performKeyEquivalent returns false.)
        let consumed_plain_tab = Self::perform_on_view(&view, mtm, KEYCODE_TAB, TAB_MOD_NONE, "");
        if consumed_plain_tab {
            fail(
                "plain Tab was WRONGLY consumed by performKeyEquivalent (won't reach the pty)"
                    .into(),
            );
        }
        let consumed_shift_tab = Self::perform_on_view(&view, mtm, KEYCODE_TAB, TAB_MOD_SHIFT, "");
        if consumed_shift_tab {
            fail("Shift+Tab was WRONGLY consumed (CSI Z won't reach the pty)".into());
        }
        let consumed_ctrl_i = Self::perform_on_view(&view, mtm, KEYCODE_I, TAB_MOD_CTRL, "");
        if consumed_ctrl_i {
            fail("Ctrl+I was WRONGLY consumed (its byte won't reach the pty)".into());
        }

        // The exact-bytes half of the regression: plain Tab and Shift+Tab still
        // encode to their PTY bytes via the pure encoder path the view uses.
        let tab_bytes = encode_tab_key(false);
        if tab_bytes != b"\t" {
            fail(format!("plain Tab must encode to \\t, got {tab_bytes:?}"));
        }
        let shift_tab_bytes = encode_tab_key(true);
        // Shift+Tab is CSI Z (back-tab) in the default (non-kitty) encoder.
        if shift_tab_bytes != b"\x1b[Z" {
            fail(format!(
                "Shift+Tab must encode to CSI Z, got {shift_tab_bytes:?}"
            ));
        }

        // --- Chords at 1 tab are harmless no-ops (no beep/crash). Close down to
        // a single tab and drive every chord; each must leave index=1/count=1. ---
        controller.close_tab(controller.active_tab().unwrap());
        controller.close_tab(controller.active_tab().unwrap());
        let (idx1, count1) = controller
            .active_visual_index()
            .unwrap_or_else(|| fail("no active tab after closing to 1".into()));
        if count1 != 1 || idx1 != 1 {
            fail(format!(
                "expected 1 tab at index 1, saw index {idx1} of {count1}"
            ));
        }
        for (kc, m, label) in [
            (KEYCODE_TAB, TAB_MOD_CTRL, "ctrl+tab @1"),
            (KEYCODE_TAB, TAB_MOD_CTRL_SHIFT, "ctrl+shift+tab @1"),
            (KEYCODE_3, TAB_MOD_CMD, "cmd+3 @1"),
            (KEYCODE_9, TAB_MOD_CMD, "cmd+9 @1"),
        ] {
            Self::send_key_equiv(controller, mtm, kc, m);
            let (i, c) = controller
                .active_visual_index()
                .unwrap_or_else(|| fail(format!("{label}: lost the active tab")));
            if i != 1 || c != 1 {
                fail(format!("{label} was not a no-op: index {i} of {c}"));
            }
        }

        println!(
            "OK: tab-keys smoke — ctrl+tab cycles 1→2→3→1, ctrl+shift+tab \
             reverses, cmd+3/cmd+9 select tab 3/last, cmd+5 clamps to last; tab \
             chords are consumed by performKeyEquivalent while plain Tab \
             (\\t) / Shift+Tab (CSI Z) / Ctrl+I fall through to the encoder; and \
             every chord at 1 tab is a no-op."
        );
        std::process::exit(0);
    }

    /// Resolve the active view and dispatch a synthetic `performKeyEquivalent:`
    /// event with the given physical keycode + tab modifiers, so the chord goes
    /// through the *real* interception path. No-op (returns) if there is no view.
    fn send_key_equiv(
        controller: &Controller,
        mtm: MainThreadMarker,
        keycode: u16,
        mods: NSEventModifierFlags,
    ) {
        Self::send_key_equiv_chars(controller, mtm, keycode, mods, "");
    }

    /// Like [`Self::send_key_equiv`] but carries `chars` as the event's
    /// `characters` / `charactersIgnoringModifiers`. The search field's editing
    /// chords (Cmd+A/C/X/V/Z) resolve on the produced character, so this variant
    /// is needed to exercise that path (e.g. Cmd+V with `chars = "v"`).
    fn send_key_equiv_chars(
        controller: &Controller,
        mtm: MainThreadMarker,
        keycode: u16,
        mods: NSEventModifierFlags,
        chars: &str,
    ) {
        if let Some(view) = controller.active_view() {
            let _ = Self::perform_on_view(&view, mtm, keycode, mods, chars);
        }
    }

    /// Build a synthetic keyDown `NSEvent` for `keycode`+`mods` (carrying `chars`
    /// as its characters) and send it to `view.performKeyEquivalent:`. Returns
    /// whether the view consumed it.
    fn perform_on_view(
        view: &TerminalView,
        _mtm: MainThreadMarker,
        keycode: u16,
        mods: NSEventModifierFlags,
        chars: &str,
    ) -> bool {
        let chars = NSString::from_str(chars);
        // SAFETY: standard keyEvent constructor; nil context; then a normal
        // performKeyEquivalent: dispatch on the main thread.
        unsafe {
            let cls = objc2::class!(NSEvent);
            let event: Option<Retained<objc2_app_kit::NSEvent>> = msg_send![
                cls,
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: mods,
                timestamp: 0.0_f64,
                windowNumber: 0_isize,
                context: std::ptr::null::<AnyObject>(),
                characters: &*chars,
                charactersIgnoringModifiers: &*chars,
                isARepeat: false,
                keyCode: keycode,
            ];
            match event {
                Some(event) => msg_send![view, performKeyEquivalent: &*event],
                None => false,
            }
        }
    }

    /// Assert the active tab's 1-based visual index equals `want`, else fail.
    fn expect_index(controller: &Controller, want: usize, label: &str) {
        match controller.active_visual_index() {
            Some((idx, _)) if idx == want => {}
            Some((idx, count)) => tabkeys_fail(format!(
                "{label}: expected index {want}, saw {idx} of {count}"
            )),
            None => tabkeys_fail(format!("{label}: no active tab")),
        }
    }

    /// Schedule the splits smoke: let the first shell draw its prompt, then run
    /// phase 1.
    pub(super) fn schedule_splits_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttySplitsSmoke:));
    }

    /// Splits smoke phase 1. Split the single pane right then down (3 panes),
    /// assert the tree shape + directional focus walk (pure geometry, no shell
    /// round-trip needed), then write a distinct marker to *each* pane's pty and
    /// schedule phase 2 to assert isolation + resize + close-collapse.
    pub(super) fn run_splits_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = splits_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at splits smoke start".into());
        };

        // Start: exactly one pane.
        if controller.active_surface_count() != Some(1) {
            fail(format!(
                "expected 1 pane at start, saw {:?}",
                controller.active_surface_count()
            ));
        }

        // Split right → 2 panes; the new pane is focused.
        controller.new_split(tab, Direction::Right);
        if controller.active_surface_count() != Some(2) {
            fail(format!(
                "after split-right expected 2 panes, saw {:?}",
                controller.active_surface_count()
            ));
        }
        // Split down → 3 panes; new pane focused.
        controller.new_split(tab, Direction::Down);
        if controller.active_surface_count() != Some(3) {
            fail(format!(
                "after split-down expected 3 panes, saw {:?}",
                controller.active_surface_count()
            ));
        }

        // Layout is 0 | (1 / 2) in flatten order. Confirm and grab ids.
        let (tab_id, surfaces) = controller
            .active_surfaces()
            .unwrap_or_else(|| fail("no active surfaces after 2 splits".into()));
        if surfaces.len() != 3 {
            fail(format!("expected 3 surfaces, saw {}", surfaces.len()));
        }
        let (left, top_right, bottom_right) = (surfaces[0], surfaces[1], surfaces[2]);

        // Focus is on the last-created pane (bottom-right).
        if controller.active_focused_surface() != Some(bottom_right) {
            fail("newest pane (bottom-right) should be focused after split".into());
        }

        // --- Directional focus walk (pure geometry). From bottom-right: ---
        //   left  → left pane; up → top-right; then from left, up/down stay.
        controller.goto_split(tab_id, Direction::Left);
        if controller.active_focused_surface() != Some(left) {
            fail("goto-left from bottom-right should focus the left pane".into());
        }
        controller.goto_split(tab_id, Direction::Right);
        // From the left pane, right goes to one of the right column panes.
        let after_right = controller.active_focused_surface();
        if after_right != Some(top_right) && after_right != Some(bottom_right) {
            fail(format!(
                "goto-right from left should focus a right-column pane, saw {after_right:?}"
            ));
        }
        // Normalise: focus top-right, then down → bottom-right.
        controller.goto_split(tab_id, Direction::Up);
        if controller.active_focused_surface() != Some(top_right) {
            fail("goto-up should reach the top-right pane".into());
        }
        controller.goto_split(tab_id, Direction::Down);
        if controller.active_focused_surface() != Some(bottom_right) {
            fail("goto-down from top-right should reach bottom-right".into());
        }

        // --- Write a distinct marker into each pane's pty. Isolation is asserted
        // in phase 2 (each marker must appear ONLY in its own pane). ---
        let markers = [
            (left, "zz-split-marker-LEFT"),
            (top_right, "zz-split-marker-TOPRIGHT"),
            (bottom_right, "zz-split-marker-BOTRIGHT"),
        ];
        for (sid, marker) in markers {
            let cmd = format!("printf '{marker}\\n'\n");
            controller.write_to_surface(tab_id, sid, cmd.as_bytes());
        }

        *self.ivars().splits_state.borrow_mut() = Some((
            tab_id,
            markers
                .iter()
                .map(|(s, m)| (*s, (*m).to_string()))
                .collect(),
        ));

        // Give the three shells time to echo + run their printf, then check.
        self.schedule_selector(1.2, sel!(ghosttySplitsSmokeCheck:));
    }

    /// Splits smoke phase 2. Assert input isolation (each marker only in its own
    /// pane), presented-pixel coverage per pane (if enabled), divider resize
    /// (adjacent panes' grids change), and close-collapse (middle pane close →
    /// 2 panes, sibling absorbs; close all → tab closes → app quits). Exits 0/1.
    pub(super) fn finish_splits_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = splits_fail;

        let (tab, markers) = self
            .ivars()
            .splits_state
            .borrow()
            .clone()
            .unwrap_or_else(|| fail("splits smoke phase-2 state missing".into()));

        // --- Input isolation: each pane's engine shows ITS marker (proof the
        // shell ran) and NONE of the others' (proof the ptys are independent and
        // keystrokes route only to the focused pane's writer). ---
        for (sid, marker) in &markers {
            let screen = controller
                .surface_screen_text(tab, *sid)
                .unwrap_or_default();
            if !screen.contains(marker) {
                fail(format!(
                    "pane {sid:?} is missing its own marker '{marker}' — its shell \
                     never ran / rendered.\n--- screen ---\n{screen}"
                ));
            }
            for (other_sid, other_marker) in &markers {
                if other_sid == sid {
                    continue;
                }
                if screen.contains(other_marker) {
                    fail(format!(
                        "input LEAK: pane {sid:?} contains another pane's marker \
                         '{other_marker}'. Writes are not isolated per surface."
                    ));
                }
            }
        }

        // --- Presented-pixel coverage: each pane rendered ink in its own rect.
        // Only when capture is enabled (QWERTTY_TERM_ASSERT_PRESENT). ---
        if std::env::var_os("QWERTTY_TERM_ASSERT_PRESENT").is_some() {
            const COVERAGE_FLOOR: i32 = 40;
            for (sid, _) in &markers {
                let delta = controller.surface_present_delta(tab, *sid).unwrap_or(0);
                if delta <= COVERAGE_FLOOR {
                    fail(format!(
                        "pane {sid:?} presented a blank frame (max bg delta {delta} \
                         <= {COVERAGE_FLOOR}): no ink in its own rect."
                    ));
                }
            }
        }

        // --- Divider resize: moving a divider changes both adjacent panes'
        // grids (engine cols/rows) and delivers a WINCH via TabIo::resize. ---
        let (left, top_right, bottom_right) = (markers[0].0, markers[1].0, markers[2].0);
        let before_left = controller
            .surface_grid(tab, left)
            .unwrap_or_else(|| fail("no grid for left pane".into()));
        let before_right = controller
            .surface_grid(tab, top_right)
            .unwrap_or_else(|| fail("no grid for top-right pane".into()));
        // The root split (path []) divides left | right. Shrink the left pane to
        // 25%.
        controller.set_active_split_ratio(&[], 0.25);
        let after_left = controller
            .surface_grid(tab, left)
            .unwrap_or_else(|| fail("no grid for left pane after resize".into()));
        let after_right = controller
            .surface_grid(tab, top_right)
            .unwrap_or_else(|| fail("no grid for top-right pane after resize".into()));
        if after_left.0 >= before_left.0 {
            fail(format!(
                "divider resize did not shrink the left pane's columns: {before_left:?} -> {after_left:?}"
            ));
        }
        if after_right.0 <= before_right.0 {
            fail(format!(
                "divider resize did not grow the right column's columns: {before_right:?} -> {after_right:?}"
            ));
        }

        // --- Slice 2: equalize, resize chords, zoom, and unfocused dimming.
        // Tree here is `left | (top_right / bottom_right)`; the root split (path
        // []) was just dragged to 0.25. ---

        // Equalize: the root's right child is a *cross-axis* (vertical) split, so
        // it counts as weight 1 → root ratio returns to 0.5 (leaf 0 vs. the
        // vertical subtree). The nested vertical split equalizes to 0.5 too.
        let (eq_left_before, _) = controller
            .surface_grid(tab, left)
            .unwrap_or_else(|| fail("no grid for left before equalize".into()));
        controller.equalize_splits(tab);
        let (eq_left_after, _) = controller
            .surface_grid(tab, left)
            .unwrap_or_else(|| fail("no grid for left after equalize".into()));
        // Left was shrunk to 25% by the drag; equalize restores it to ~50%, so
        // its column count must grow back.
        if eq_left_after <= eq_left_before {
            fail(format!(
                "equalize did not restore the left pane toward 50% \
                 (cols {eq_left_before} -> {eq_left_after})"
            ));
        }
        // After equalize the left and the right column should be near-equal width
        // (root ratio 0.5). Assert the left is within ~15% of the right column's
        // width by comparing columns (top_right spans the right column's width).
        let (left_cols, _) = controller.surface_grid(tab, left).unwrap();
        let (right_cols, _) = controller.surface_grid(tab, top_right).unwrap();
        let ratio = left_cols as f64 / (left_cols + right_cols) as f64;
        if !(0.35..=0.65).contains(&ratio) {
            fail(format!(
                "after equalize the split should be ~50/50, saw left/right col \
                 ratio {ratio:.2} ({left_cols} vs {right_cols})"
            ));
        }

        // Resize chord: shrink the left pane with a `resize_split` Left step
        // (cmd+ctrl+shift+left). It moves the root horizontal split; the left
        // pane's columns must drop and the right column's must grow (WINCH both).
        let (rc_left_before, _) = controller.surface_grid(tab, left).unwrap();
        let (rc_right_before, _) = controller.surface_grid(tab, top_right).unwrap();
        controller.resize_split(tab, Direction::Left);
        let (rc_left_after, _) = controller.surface_grid(tab, left).unwrap();
        let (rc_right_after, _) = controller.surface_grid(tab, top_right).unwrap();
        if rc_left_after >= rc_left_before {
            fail(format!(
                "resize_split Left did not shrink the left pane \
                 ({rc_left_before} -> {rc_left_after})"
            ));
        }
        if rc_right_after <= rc_right_before {
            fail(format!(
                "resize_split Left did not grow the right column \
                 ({rc_right_before} -> {rc_right_after})"
            ));
        }
        // Re-equalize so the geometry is symmetric for the zoom/dimming checks.
        controller.equalize_splits(tab);

        // Zoom: focus the middle pane (top_right) and toggle zoom. It must fill
        // the whole container; the other panes hide; the tree records the zoom.
        controller.focus_surface_in_tab(tab, top_right);
        controller.toggle_split_zoom(tab);
        if controller.active_zoomed_surface() != Some(top_right) {
            fail("toggle_split_zoom did not record the middle pane as zoomed".into());
        }
        let container = controller
            .active_container_rect()
            .unwrap_or_else(|| fail("no container rect while zoomed".into()));
        let zoomed_rect = controller
            .surface_rect(tab, top_right)
            .unwrap_or_else(|| fail("no rect for zoomed pane".into()));
        // The zoomed pane fills the container (within 1px of each dimension).
        if (zoomed_rect.w - container.w).abs() > 1.0 || (zoomed_rect.h - container.h).abs() > 1.0 {
            fail(format!(
                "zoomed pane should fill the container {container:?}, saw {zoomed_rect:?}"
            ));
        }
        // The other two panes are hidden while zoomed.
        for sid in [left, bottom_right] {
            if controller.surface_is_hidden(tab, sid) != Some(true) {
                fail(format!(
                    "pane {sid:?} should be hidden while another is zoomed"
                ));
            }
        }
        if controller.surface_is_hidden(tab, top_right) != Some(false) {
            fail("the zoomed pane must be visible".into());
        }

        // Unzoom via a second toggle → frames restored exactly (all panes shown).
        let left_rect_before_zoom = controller.surface_rect(tab, left);
        controller.toggle_split_zoom(tab);
        if controller.active_zoomed_surface().is_some() {
            fail("second toggle_split_zoom did not unzoom".into());
        }
        for sid in [left, top_right, bottom_right] {
            if controller.surface_is_hidden(tab, sid) != Some(false) {
                fail(format!("pane {sid:?} should be visible after unzoom"));
            }
        }
        // The left pane's rect returns to what it was before zooming (the split
        // layout is preserved through zoom/unzoom).
        if let (Some(before), Some(after)) =
            (left_rect_before_zoom, controller.surface_rect(tab, left))
            && ((before.w - after.w).abs() > 1.0 || (before.h - after.h).abs() > 1.0)
        {
            fail(format!(
                "unzoom did not restore the split layout: left rect {before:?} -> {after:?}"
            ));
        }

        // Zoom + a new split unzooms-then-splits (upstream `inserting` resets
        // zoom). Zoom the left pane, then create a split; the tree must not be
        // zoomed afterward and the pane count grows.
        controller.focus_surface_in_tab(tab, left);
        controller.toggle_split_zoom(tab);
        if controller.active_zoomed_surface() != Some(left) {
            fail("failed to zoom the left pane".into());
        }
        controller.new_split(tab, Direction::Right);
        if controller.active_zoomed_surface().is_some() {
            fail("creating a split should have unzoomed (upstream inserting resets zoom)".into());
        }
        if controller.active_surface_count() != Some(4) {
            fail(format!(
                "zoom + new_split should yield 4 panes, saw {:?}",
                controller.active_surface_count()
            ));
        }
        // Close the pane we just added to return to the 3-pane layout for the
        // dimming + remaining checks. The new pane is the focused one.
        let new_pane = controller
            .active_focused_surface()
            .unwrap_or_else(|| fail("no focused pane after zoom+split".into()));
        controller.close_surface(tab, new_pane);
        if controller.active_surface_count() != Some(3) {
            fail(format!(
                "expected 3 panes after closing the extra, saw {:?}",
                controller.active_surface_count()
            ));
        }

        // --- Unfocused dimming: with capture on, a pane's presented mean luma
        // drops when it is UNFOCUSED (multi-pane tab) and returns when focused,
        // and a pane in a single-pane tab is never dimmed. Only when capture is
        // enabled (readback). ---
        if std::env::var_os("QWERTTY_TERM_ASSERT_PRESENT").is_some() {
            // Re-feed a screenful of bright text into the left pane's engine and
            // sample the *peak* presented luma over a few ticks: the running shell
            // may redraw/scroll and the parse→snapshot→present→readback pipeline
            // lags a frame, so the ink's brightness shows up on the peak frame,
            // not necessarily the last. This makes the measurement robust to shell
            // interference and readback lag while still isolating the dim effect
            // (focused = undimmed, so its peak is brighter than the unfocused,
            // dimmed peak of the same ink).
            let bright: String = std::iter::repeat_n("#", 32 * 40)
                .collect::<String>()
                .as_bytes()
                .chunks(32)
                .map(|c| format!("{}\r\n", std::str::from_utf8(c).unwrap()))
                .collect();
            let peak_luma = |c: &Controller| -> f64 {
                c.feed_surface_output(tab, left, bright.as_bytes());
                let mut peak = 0.0f64;
                for _ in 0..8 {
                    c.tick();
                    if let Some(l) = c.surface_present_luma(tab, left) {
                        peak = peak.max(l);
                    }
                }
                peak
            };

            // Focus the left pane → renders undimmed. Peak luma is the bright ink.
            controller.focus_surface_in_tab(tab, left);
            let focused_luma = peak_luma(controller);

            // Focus a different pane so `left` becomes unfocused → dimmed. The
            // same ink now dims toward the dark background at overlay alpha 0.3.
            controller.focus_surface_in_tab(tab, bottom_right);
            let dimmed_luma = peak_luma(controller);

            if dimmed_luma + 2.0 >= focused_luma {
                fail(format!(
                    "unfocused-split dimming did not reduce the left pane's mean luma \
                     (focused {focused_luma:.2}, unfocused {dimmed_luma:.2})"
                ));
            }

            // Re-focus the left pane → dimming lifts, luma returns to the bright
            // baseline (within a small tolerance).
            controller.focus_surface_in_tab(tab, left);
            let refocused_luma = peak_luma(controller);
            if refocused_luma + 2.0 < focused_luma {
                fail(format!(
                    "re-focusing the left pane did not restore its brightness \
                     (was {focused_luma:.2}, now {refocused_luma:.2})"
                ));
            }
        }

        // --- Per-pane scrollback isolation: fill the left pane's scrollback,
        // scroll IT back with wheel-up events, and assert only that pane's
        // viewport offset moved (the top-right pane stays pinned to the live
        // area). Proves each split pane owns its own scrollback offset. ---
        {
            // Push plenty of lines straight into the left pane's engine so it
            // has scrollback to reveal. Feeding the engine directly (not the
            // shell's stdin) makes the fill synchronous so the offset check
            // below is deterministic. Its grid is small, so ~120 lines is well
            // over a screen.
            let mut fill = String::new();
            for i in 0..120 {
                fill.push_str(&format!("SCROLLBACK-{i:03}\r\n"));
            }
            controller.feed_surface_output(tab, left, fill.as_bytes());
        }
        // Both panes start pinned to the bottom.
        if controller.surface_scrollback_offset(tab, left) != Some(0)
            || controller.surface_scrollback_offset(tab, top_right) != Some(0)
        {
            fail("panes should start at scrollback offset 0".into());
        }
        // Wheel the LEFT pane up several ticks (positive yoff = up into history).
        for _ in 0..5 {
            controller.wheel_to_surface(
                tab,
                left,
                1.0,
                false,
                qwertty_term_input::key_mods::Mods::default(),
            );
        }
        let left_off = controller.surface_scrollback_offset(tab, left).unwrap_or(0);
        if left_off == 0 {
            fail("wheel-up on the left pane did not move its scrollback offset".into());
        }
        // The OTHER pane must be unaffected.
        if controller.surface_scrollback_offset(tab, top_right) != Some(0) {
            fail(format!(
                "scrolling the left pane moved the top-right pane's viewport \
                 (offset {:?}); per-pane scrollback is not isolated",
                controller.surface_scrollback_offset(tab, top_right)
            ));
        }

        // --- Poison resilience (app-hardening): crash ONE pane's engine (the
        // field-observed cascade — the parse thread panics holding the lock) and
        // assert the whole app survives: that pane is marked dead + banners while
        // every other pane keeps rendering and stays alive. ---
        {
            // All three panes are healthy before the crash.
            for sid in [left, top_right, bottom_right] {
                if controller.surface_is_dead(tab, sid) != Some(false) {
                    fail(format!(
                        "pane {sid:?} should be healthy before the poison test"
                    ));
                }
            }
            // Poison the top-right pane's engine lock.
            controller.poison_surface_engine(tab, top_right);
            // Drive one pace tick: it must NOT panic (pre-fix, the first
            // `engine.lock().unwrap()` here took the whole app down). The tick
            // observes the poison, marks the pane dead, shuts its io down, and
            // paints the crash banner.
            controller.tick();

            if controller.surface_is_dead(tab, top_right) != Some(true) {
                fail("the poisoned pane was not marked dead after a tick".into());
            }
            // Crucially, the app survived and the OTHER panes are still healthy
            // and still present (the crash degraded to one dead SURFACE, not a
            // dead app). The tab is unchanged (dead panes stay open, not closed).
            if controller.surface_is_dead(tab, left) != Some(false)
                || controller.surface_is_dead(tab, bottom_right) != Some(false)
            {
                fail("a crash in one pane wrongly marked a sibling pane dead".into());
            }
            if controller.active_surface_count() != Some(3) {
                fail(format!(
                    "the crashed pane must stay open (banner), not close: expected 3 \
                     panes, saw {:?}",
                    controller.active_surface_count()
                ));
            }
            // The dead pane's engine now shows the crash banner (proof it settled
            // and rendered a final state rather than freezing/crashing).
            let banner_screen = controller
                .surface_screen_text(tab, top_right)
                .unwrap_or_default();
            if !banner_screen.contains("terminal crashed") {
                fail(format!(
                    "the dead pane should show the 'terminal crashed' banner, saw:\n{banner_screen}"
                ));
            }
            // A second tick still doesn't panic and doesn't re-close anything.
            controller.tick();
            if controller.active_surface_count() != Some(3) {
                fail("a second tick after the crash disturbed the pane count".into());
            }
        }

        // --- Close-collapse: close the middle pane (top-right). The tree
        // collapses so the sibling (bottom-right) absorbs the right column →
        // 2 panes remain. (This also cleanly closes the crashed pane, proving a
        // dead pane is still closable.) ---
        controller.close_surface(tab, top_right);
        if controller.active_surface_count() != Some(2) {
            fail(format!(
                "closing the middle pane should leave 2, saw {:?}",
                controller.active_surface_count()
            ));
        }
        let (_, remaining) = controller
            .active_surfaces()
            .unwrap_or_else(|| fail("no surfaces after middle close".into()));
        if remaining.contains(&top_right) {
            fail("closed pane still present after collapse".into());
        }
        if !remaining.contains(&left) || !remaining.contains(&bottom_right) {
            fail("collapse dropped the wrong panes".into());
        }

        // --- Close the rest: closing every pane closes the tab, and (last tab)
        // quits the app. Close the two survivors; the second close removes the
        // last pane → close_tab → 0 tabs → app terminate. ---
        controller.close_surface(tab, left);
        if controller.active_surface_count() != Some(1) {
            fail(format!(
                "after closing another pane expected 1, saw {:?}",
                controller.active_surface_count()
            ));
        }
        // The final pane close collapses to a tab close.
        controller.close_surface(tab, bottom_right);
        if controller.tab_count() != 0 {
            fail(format!(
                "closing the last pane should close the tab (0 tabs), saw {}",
                controller.tab_count()
            ));
        }

        println!(
            "OK: splits smoke — split-right + split-down build 3 isolated shells \
             (each marker only in its own pane), directional focus walks the grid, \
             a divider drag resizes both adjacent panes' grids, equalize restores \
             even ratios, a resize_split chord shrinks/grows adjacent panes (WINCH), \
             zoom fills the container + hides the rest and unzoom restores the \
             layout exactly, zoom+new_split unzooms-then-splits, unfocused panes dim \
             (mean luma drops, restored on refocus), wheel-scrolling one pane back \
             leaves the others pinned to the live area (per-pane scrollback \
             isolation), poisoning one pane's engine marks only that pane dead \
             (crash banner) while the app + sibling panes survive, closing the \
             middle pane collapses to 2 with the sibling absorbing the space, and \
             closing every pane closes the tab."
        );
        std::process::exit(0);
    }

    /// Schedule the keybind smoke: let the shell draw its prompt, then run phase 1.
    pub(super) fn schedule_keybind_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyKeybindSmoke:));
    }

    /// Keybind smoke phase 1. The controller was seeded with
    /// `shift+enter=text:zzKBMARKERzz` (see `main::run_window`). Deliver a
    /// synthetic **Shift+Return** keyDown through the real window key path: it
    /// must hit `TerminalView::keyDown:` → `try_handle_text_keybind` → the
    /// controller's keybind table BEFORE the encoder, and send the literal marker
    /// bytes to the focused pane's pty (so the shell echoes the marker). Then a
    /// plain **Return** (no shift) must NOT match the binding and instead encode
    /// to CR, submitting the line (so the marker runs → "command not found"
    /// appears, proving plain enter still sends `\r`). Phase 2 asserts the screen.
    pub(super) fn run_keybind_smoke(&self) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        let controller = &self.ivars().controller;

        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);

        // Shift+Return: the seeded `text:` binding fires (marker bytes → pty).
        Self::send_keydown(
            &app,
            win_num,
            KEYCODE_RETURN,
            "\r",
            NSEventModifierFlags::Shift,
        );
        // Plain Return: not bound → encoder sends CR → the marker line is
        // submitted and runs.
        Self::send_keydown(
            &app,
            win_num,
            KEYCODE_RETURN,
            "\r",
            NSEventModifierFlags::empty(),
        );

        // Give the shell time to echo the marker + run it, then check.
        self.schedule_selector(1.0, sel!(ghosttyKeybindSmokeCheck:));
    }

    /// Keybind smoke phase 2: the focused pane's screen must contain the marker
    /// (proof shift+enter routed the `text:` bytes to the pty via the keybind
    /// path). Because plain Return then submitted it, the marker appears at least
    /// once (its echo). Exits 0/1.
    pub(super) fn finish_keybind_smoke(&self) {
        let controller = &self.ivars().controller;
        let screen = controller.active_screen_text().unwrap_or_default();
        const MARKER: &str = "zzKBMARKERzz";
        let count = screen.matches(MARKER).count();
        if count < 1 {
            eprintln!(
                "FAIL: keybind smoke — the shift+enter `text:` binding did not reach \
                 the pty: marker '{MARKER}' absent from the focused pane. The keybind \
                 path (keyDown → try_handle_text_keybind → controller) is broken.\n\
                 ----- screen -----\n{screen}\n------------------"
            );
            std::process::exit(1);
        }
        println!(
            "OK: keybind smoke — shift+enter fired the seeded `text:` binding, \
             sending its literal bytes to the focused pane's pty (marker '{MARKER}' \
             found {count}x), and a plain enter fell through to the encoder (CR) to \
             submit the line. The maintainer's exact `\\x1b\\r` bytes are unit-tested \
             in keybind.rs."
        );
        std::process::exit(0);
    }

    /// Build + dispatch a synthetic keyDown `NSEvent` through the app responder
    /// chain (`app.sendEvent`), the exact path a hardware keystroke takes to
    /// `TerminalView::keyDown:`. `chars` is the event's characters string.
    fn send_keydown(
        app: &NSApplication,
        win_num: isize,
        keycode: u16,
        chars: &str,
        mods: NSEventModifierFlags,
    ) {
        let ns_chars = NSString::from_str(chars);
        // SAFETY: standard keyDown NSEvent constructor; nil context; main-thread
        // dispatch through the app like a real event.
        unsafe {
            let cls = objc2::class!(NSEvent);
            let event: Option<Retained<objc2_app_kit::NSEvent>> = msg_send![
                cls,
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: mods,
                timestamp: 0.0_f64,
                windowNumber: win_num,
                context: std::ptr::null::<AnyObject>(),
                characters: &*ns_chars,
                charactersIgnoringModifiers: &*ns_chars,
                isARepeat: false,
                keyCode: keycode,
            ];
            if let Some(event) = event {
                app.sendEvent(&event);
            }
        }
    }

    /// Schedule the focus-reporting smoke: let the first shell draw its prompt,
    /// then run phase 1.
    pub(super) fn schedule_focus_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyFocusSmoke:));
    }

    /// Focus-reporting smoke phase 1 (per-pane mode-1004, app-hardening). Split
    /// into two panes, run `cat -v` in each (so any bytes we send to a pane's pty
    /// are echoed back with control chars made visible — ESC shows as `^[`), and
    /// enable focus reporting (mode 1004) in BOTH engines by feeding the SM
    /// sequence straight into each engine (so `focus_reporting()` is true without
    /// needing the child to emit it). Phase 2 focus-switches and asserts the
    /// focus-in/out bytes land at the right ptys.
    pub(super) fn run_focus_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = focus_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at focus smoke start".into());
        };
        // Split right → 2 panes; the new (right) pane is focused.
        controller.new_split(tab, Direction::Right);
        let (tab_id, surfaces) = controller
            .active_surfaces()
            .unwrap_or_else(|| fail("no surfaces after split".into()));
        if surfaces.len() != 2 {
            fail(format!("expected 2 panes, saw {}", surfaces.len()));
        }
        let (left, right) = (surfaces[0], surfaces[1]);

        // Run `cat -v` in each pane so sent bytes echo back visibly (^[ for ESC).
        controller.write_to_surface(tab_id, left, b"exec cat -v\n");
        controller.write_to_surface(tab_id, right, b"exec cat -v\n");

        // Enable mode 1004 in BOTH engines (feed the SM sequence directly so it
        // sets the engine mode deterministically, without the child's help).
        controller.feed_surface_output(tab_id, left, b"\x1b[?1004h");
        controller.feed_surface_output(tab_id, right, b"\x1b[?1004h");

        *self.ivars().focus_state.borrow_mut() = Some((tab_id, left, right));

        // Give `cat -v` a beat to take over each pty, then focus-switch + assert.
        self.schedule_selector(0.8, sel!(ghosttyFocusSmokeCheck:));
    }

    /// Focus-reporting smoke phase 2. The right pane is focused (mode 1004 now on
    /// in both). Switch focus to the LEFT pane: that must send the RIGHT pane
    /// focus-OUT (`CSI O`) and the LEFT pane focus-IN (`CSI I`), each delivered to
    /// that pane's OWN pty (proof reporting is per-SURFACE, not per-tab). With
    /// `cat -v` echoing, the left pane's screen shows `^[[I` and the right's shows
    /// `^[[O`. Then switch back and assert the reverse. Exits 0/1.
    pub(super) fn finish_focus_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = focus_fail;
        let (tab, left, right) = self
            .ivars()
            .focus_state
            .borrow()
            .unwrap_or_else(|| fail("focus smoke phase-2 state missing".into()));

        // Sanity: right is focused coming out of the split.
        if controller.active_focused_surface() != Some(right) {
            fail("the newly-split (right) pane should be focused before the switch".into());
        }

        // Switch focus right → left: right gets CSI O, left gets CSI I.
        controller.focus_surface_in_tab(tab, left);
        // Let cat -v echo the bytes back and the engine render them.
        Self::spin(0.4);

        let left_screen = controller
            .surface_screen_text(tab, left)
            .unwrap_or_default();
        let right_screen = controller
            .surface_screen_text(tab, right)
            .unwrap_or_default();
        // `cat -v` renders ESC as `^[`, so CSI I = `^[[I`, CSI O = `^[[O`.
        if !left_screen.contains("^[[I") {
            fail(format!(
                "focus-IN (CSI I → '^[[I') did not reach the newly-focused LEFT pane's \
                 pty.\n--- left screen ---\n{left_screen}"
            ));
        }
        if !right_screen.contains("^[[O") {
            fail(format!(
                "focus-OUT (CSI O → '^[[O') did not reach the un-focused RIGHT pane's \
                 pty.\n--- right screen ---\n{right_screen}"
            ));
        }
        // Cross-check: the focus-in went to LEFT only (right didn't get a spurious
        // CSI I from this switch beyond what it may already show), and left got
        // its CSI I. The decisive per-surface property is that each pane received
        // the correct direction — asserted above.

        // Switch back left → right: left gets CSI O, right gets CSI I.
        controller.focus_surface_in_tab(tab, right);
        Self::spin(0.4);
        let left_screen2 = controller
            .surface_screen_text(tab, left)
            .unwrap_or_default();
        let right_screen2 = controller
            .surface_screen_text(tab, right)
            .unwrap_or_default();
        if !right_screen2.contains("^[[I") {
            fail(format!(
                "focus-IN did not reach the RIGHT pane after switching back.\n\
                 --- right screen ---\n{right_screen2}"
            ));
        }
        if !left_screen2.contains("^[[O") {
            fail(format!(
                "focus-OUT did not reach the LEFT pane after switching away.\n\
                 --- left screen ---\n{left_screen2}"
            ));
        }

        println!(
            "OK: focus smoke — with mode 1004 on in two panes, switching pane focus \
             delivers CSI I (focus-in) to the newly-focused pane's pty and CSI O \
             (focus-out) to the previously-focused pane's pty, per SURFACE. Switching \
             back delivers the reverse. Per-pane focus reporting works."
        );
        std::process::exit(0);
    }

    /// Schedule the search smoke: give the shell a beat, then run phase 1.
    pub(super) fn schedule_search_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttySearchSmoke:));
    }

    /// Search smoke phase 1. Fill the focused pane's scrollback with known
    /// content (many filler lines plus 3 lines carrying a distinctive marker,
    /// pushing the first markers up into history), then drive **Cmd+F** through
    /// the real `performKeyEquivalent:` path (opening the overlay), and set the
    /// needle to the marker (the exact call the overlay's field delegate makes
    /// on each keystroke). Assert the counter reads 3. Phase 2 navigates and
    /// checks that Escape restores PTY input.
    pub(super) fn run_search_smoke(&self) {
        let controller = &self.ivars().controller;
        let mtm = self.mtm();
        let fail = search_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at search smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at search smoke start".into());
        };

        // Fill the scrollback deterministically by feeding engine output
        // directly (no async pty round-trip): 60 filler lines interleaved with
        // exactly 3 marker lines, so the first markers land in history and the
        // whole-scrollback search must reach them.
        let marker = "NEEDLEZZ";
        let mut content = String::new();
        for i in 0..60u32 {
            if i == 5 || i == 30 || i == 55 {
                content.push_str(marker);
                content.push_str(" line\r\n");
            } else {
                content.push_str("filler filler filler\r\n");
            }
        }
        controller.feed_surface_output(tab, surface, content.as_bytes());

        // Cmd+F through the real interception path → opens the overlay.
        Self::send_key_equiv(controller, mtm, KEYCODE_F, TAB_MOD_CMD);
        if !controller.active_search_is_active() {
            fail("Cmd+F did not open the search bar (search state not active)".into());
        }

        // Type the needle (the field-delegate path).
        controller.search_set_needle(tab, surface, marker);

        let count = controller.active_search_match_count().unwrap_or(0);
        if count != 3 {
            fail(format!(
                "expected 3 matches for '{marker}' over the scrollback, saw {count}"
            ));
        }
        // The first match is current (index 0) and the viewport scrolled to it.
        if controller.active_search_current_index() != Some(0) {
            fail(format!(
                "first search result should be current (index 0), saw {:?}",
                controller.active_search_current_index()
            ));
        }

        *self.ivars().search_state.borrow_mut() = Some((tab, surface));
        self.schedule_selector(0.3, sel!(ghosttySearchSmokeCheck:));
    }

    /// Search smoke phase 2: navigate next/next/prev asserting the current-match
    /// index (and thus the viewport offset — each match is on a distinct row, so
    /// the offset lands on that row) advances, then Escape and assert typed bytes
    /// reach the pty again (input restored). Exits 0/1.
    pub(super) fn finish_search_smoke(&self) {
        let controller = &self.ivars().controller;
        let mtm = self.mtm();
        let fail = search_fail;
        let (tab, surface) = self
            .ivars()
            .search_state
            .borrow()
            .unwrap_or_else(|| fail("search smoke phase-2 state missing".into()));

        // Record each match's scroll offset as we navigate — every match is on a
        // different scrollback row, so the offset must change on each step.
        let off0 = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);

        // next → index 1 (the middle marker).
        controller.search_navigate_next(tab, surface);
        if controller.active_search_current_index() != Some(1) {
            fail(format!(
                "after next, expected current index 1, saw {:?}",
                controller.active_search_current_index()
            ));
        }
        let off1 = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);

        // next → index 2 (the last marker; near the live area → smaller offset).
        controller.search_navigate_next(tab, surface);
        if controller.active_search_current_index() != Some(2) {
            fail(format!(
                "after next, expected current index 2, saw {:?}",
                controller.active_search_current_index()
            ));
        }
        let off2 = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);

        // prev → back to index 1, and the offset must return to off1.
        controller.search_navigate_previous(tab, surface);
        if controller.active_search_current_index() != Some(1) {
            fail(format!(
                "after prev, expected current index 1, saw {:?}",
                controller.active_search_current_index()
            ));
        }
        let off1b = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);

        // The offsets must be distinct across rows and deterministic per match:
        // earlier markers are further up history (larger offset).
        if !(off0 > off1 && off1 > off2) {
            fail(format!(
                "viewport offsets should decrease as we navigate toward newer \
                 matches (off0={off0}, off1={off1}, off2={off2})"
            ));
        }
        if off1b != off1 {
            fail(format!(
                "navigating back to a match must land on the same viewport offset \
                 (off1={off1}, off1b={off1b})"
            ));
        }

        // The overlay's nav buttons drive next/previous through their real
        // target-action wiring (upstream parity: ↓ = next, ↑ = previous). We're
        // at index 1; the down button advances to 2, the up button steps back.
        use crate::searchkeys::SearchButton;
        controller.active_search_click_button(SearchButton::Next);
        if controller.active_search_current_index() != Some(2) {
            fail(format!(
                "next button should advance to index 2, saw {:?}",
                controller.active_search_current_index()
            ));
        }
        controller.active_search_click_button(SearchButton::Prev);
        if controller.active_search_current_index() != Some(1) {
            fail(format!(
                "previous button should step back to index 1, saw {:?}",
                controller.active_search_current_index()
            ));
        }
        // A nav button keeps keyboard focus in the field (so typing continues).
        if !controller.active_search_field_is_editing() {
            fail("a nav-button click dropped keyboard focus from the search field".into());
        }

        // The search field behaves like a standard text box: while it is being
        // edited, Cmd+V must paste into the FIELD, not the shell. (Before the
        // field-editor routing this pasted the clipboard into the pty — a real
        // hazard.) The overlay made the field first responder when Cmd+F opened
        // it, so assert that, then drive Cmd+V through the real key-equiv path.
        if !controller.active_search_field_is_editing() {
            fail(
                "search field is not first responder after opening — cannot verify \
                 field-editor key routing (the overlay should have focused it)"
                    .into(),
            );
        }
        // A distinctive clipboard payload that does NOT occur in the scrollback,
        // so if it (wrongly) reached the pty it would be unmistakable on screen.
        let paste_guard = "PASTEGUARDZZ";
        if !crate::clipboard::write(paste_guard) {
            fail("could not seed the clipboard for the paste-routing check".into());
        }
        Self::send_key_equiv_chars(controller, mtm, KEYCODE_V, TAB_MOD_CMD, "v");
        // Let any (erroneous) pty paste echo at the prompt.
        Self::spin(0.5);
        let screen = controller
            .surface_screen_text(tab, surface)
            .unwrap_or_default();
        if screen.contains(paste_guard) {
            fail(format!(
                "Cmd+V while editing the search field pasted into the shell (marker \
                 '{paste_guard}' appeared on screen) — the field-editor routing did \
                 not intercept it.\n--- screen ---\n{screen}"
            ));
        }
        // ...and it DID land in the field: the paste fires the field delegate's
        // controlTextDidChange, so the needle now carries the pasted text.
        if controller.active_search_needle().as_deref() != Some(paste_guard) {
            fail(format!(
                "Cmd+V while editing the search field did not paste into the field \
                 (needle is {:?}, expected {paste_guard:?})",
                controller.active_search_needle()
            ));
        }

        // Escape restores PTY input: send Escape (gated on search active) via the
        // real key-equiv path → closes the bar. Then type a marker through the
        // real keyDown path and assert it reaches the pty (echoes back).
        Self::send_key_equiv(controller, mtm, KEYCODE_ESCAPE, TAB_MOD_NONE);
        if controller.active_search_is_active() {
            fail("Escape did not close the search bar".into());
        }

        // Type a distinctive marker string through the real window key path (the
        // focused pane's view should be first responder again after close).
        let app = NSApplication::sharedApplication(mtm);
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);
        for ch in "echo AFTERSEARCH".chars() {
            let (keycode, chars) = synth_key_for_char(ch);
            Self::send_keydown(
                &app,
                win_num,
                keycode,
                &chars,
                NSEventModifierFlags::empty(),
            );
        }
        Self::send_keydown(
            &app,
            win_num,
            KEYCODE_RETURN,
            "\r",
            NSEventModifierFlags::empty(),
        );

        // Let the shell echo + run it.
        Self::spin(1.0);
        let screen = controller
            .surface_screen_text(tab, surface)
            .unwrap_or_default();
        if !screen.contains("AFTERSEARCH") {
            fail(format!(
                "after Escape, typed input did not reach the pty (marker \
                 'AFTERSEARCH' absent) — closing search did not restore terminal \
                 first-responder focus.\n--- screen ---\n{screen}"
            ));
        }

        // The close (✕) button ends the search through its real target-action
        // wiring: re-open, then click close and assert the search is inactive.
        controller.search_start(tab);
        if !controller.active_search_is_active() {
            fail("re-opening search for the close-button check did not activate it".into());
        }
        controller.active_search_click_button(SearchButton::Close);
        if controller.active_search_is_active() {
            fail("the close (✕) button did not end the search".into());
        }

        println!(
            "OK: search smoke — Cmd+F opened the overlay, typing the needle found \
             all 3 markers across scrollback (counter 1/3), next/next/prev moved the \
             current match and scrolled the viewport to each match's row (offsets \
             {off0} → {off1} → {off2}, back to {off1b}), the ↓/↑ nav buttons stepped \
             the match, Escape closed the bar restoring PTY input, and the ✕ button \
             ended a re-opened search."
        );
        std::process::exit(0);
    }

    /// Schedule the selection smoke: let the first shell draw its prompt, then
    /// run the gesture sequence.
    pub(super) fn schedule_selection_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttySelectionSmoke:));
    }

    /// Deliver one synthetic mouse event to the pane view's real
    /// `mouseDown:`/`mouseDragged:`/`mouseUp:` handler. `location` is in
    /// window base coordinates (see [`Controller::surface_cell_window_point`])
    /// — the view converts via `convertPoint:fromView:` exactly as it does
    /// for a real event. Delivery is direct (not `sendEvent` hit-testing,
    /// which can enter AppKit's nested window-drag tracking loop for a
    /// synthetic down near the titlebar and deadlock). `clickCount` is fixed
    /// at 1: the gesture layer does its own time+distance click counting
    /// (upstream `SelectionGesture` parity), so double/triple clicks are just
    /// successive down/up pairs.
    fn send_mouse(
        view: &crate::view::TerminalView,
        win_num: isize,
        ty: NSEventType,
        location: NSPoint,
        mods: NSEventModifierFlags,
    ) {
        // SAFETY: standard mouse NSEvent constructor; nil context; delivered
        // on the main thread to the view's responder methods.
        unsafe {
            let cls = objc2::class!(NSEvent);
            let event: Option<Retained<objc2_app_kit::NSEvent>> = msg_send![
                cls,
                mouseEventWithType: ty,
                location: location,
                modifierFlags: mods,
                timestamp: 0.0_f64,
                windowNumber: win_num,
                context: std::ptr::null::<AnyObject>(),
                eventNumber: 0_isize,
                clickCount: 1_isize,
                pressure: 1.0_f32,
            ];
            let Some(event) = event else { return };
            match ty {
                NSEventType::LeftMouseDown => {
                    let _: () = msg_send![view, mouseDown: &*event];
                }
                NSEventType::LeftMouseDragged => {
                    let _: () = msg_send![view, mouseDragged: &*event];
                }
                _ => {
                    let _: () = msg_send![view, mouseUp: &*event];
                }
            }
        }
    }

    /// One synthetic left click (down + up) at `location`.
    fn send_click(
        view: &crate::view::TerminalView,
        win_num: isize,
        location: NSPoint,
        mods: NSEventModifierFlags,
    ) {
        Self::send_mouse(view, win_num, NSEventType::LeftMouseDown, location, mods);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseUp, location, mods);
    }

    /// Selection smoke: feed a deterministic screen, then drive the mouse
    /// gestures through the real window event path and assert the engine's
    /// selection text after each:
    ///
    /// 1. double-click on `beta-gamma` selects the word (`-` is not in the
    ///    upstream boundary set — `selection_codepoints.zig`);
    /// 2. triple-click selects the whole (trimmed) line;
    /// 3. a fresh single click clears the selection;
    /// 4. press–drag–release selects by cell with the 60% threshold;
    /// 5. a shift-click past the old end extends the selection
    ///    (`Surface.zig:3785`);
    /// 6. a drag parked at the top edge autoscrolls the viewport into
    ///    scrollback, extending the selection with history content, and stops
    ///    on release.
    ///
    /// Exits 0/1.
    pub(super) fn run_selection_smoke(&self) {
        let controller = &self.ivars().controller;
        let mtm = self.mtm();
        let fail = selection_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at selection smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at selection smoke start".into());
        };

        let app = NSApplication::sharedApplication(mtm);
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);
        let view = controller
            .surface_view(tab, surface)
            .unwrap_or_else(|| fail("no view for the focused surface".into()));
        let view = &*view;

        // Deterministic screen: clear + home, then known rows (fed straight
        // into the engine — no pty round-trip).
        controller.feed_surface_output(tab, surface, b"\x1b[2J\x1b[H");
        controller.feed_surface_output(
            tab,
            surface,
            b"alpha beta-gamma delta\r\n\r\nthird line here\r\n",
        );
        Self::spin(0.1);

        // Scenario separator: anything longer than the click-repeat interval
        // starts a fresh click sequence.
        let gap = (crate::gesture::click_interval() + std::time::Duration::from_millis(250))
            .as_secs_f64();
        let pt = |col: f64, row: f64| {
            controller
                .surface_cell_window_point(tab, surface, col, row)
                .unwrap_or_else(|| fail("cell → window point mapping failed".into()))
        };
        let none = NSEventModifierFlags::empty();
        let selection = || controller.surface_selection_string(tab, surface);

        // 1. Double-click the middle of "beta-gamma" (row 0, cols 6..15).
        let word_pt = pt(10.5, 0.5);
        Self::send_click(view, win_num, word_pt, none);
        Self::send_click(view, win_num, word_pt, none);
        let sel = selection();
        if sel.as_deref() != Some("beta-gamma") {
            fail(format!(
                "double-click should select the word 'beta-gamma' (hyphen is \
                 not a boundary), got {sel:?}"
            ));
        }

        // 2. Triple-click selects the whole trimmed line.
        Self::spin(gap);
        Self::send_click(view, win_num, word_pt, none);
        Self::send_click(view, win_num, word_pt, none);
        Self::send_click(view, win_num, word_pt, none);
        let sel = selection();
        if sel.as_deref() != Some("alpha beta-gamma delta") {
            fail(format!(
                "triple-click should select the line 'alpha beta-gamma delta', \
                 got {sel:?}"
            ));
        }

        // 3. A fresh single click clears the selection.
        Self::spin(gap);
        Self::send_click(view, win_num, pt(12.5, 0.5), none);
        let sel = selection();
        if sel.is_some() {
            fail(format!("a fresh single click should clear, got {sel:?}"));
        }

        // 4. Cell drag: press in the left part of col 0, drag to the right
        //    part of col 4, release → "alpha" (both cells inside the 60%
        //    threshold rule).
        Self::spin(gap);
        let from = pt(0.2, 0.5);
        let to = pt(4.8, 0.5);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseDown, from, none);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseDragged, to, none);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseUp, to, none);
        let sel = selection();
        if sel.as_deref() != Some("alpha") {
            fail(format!("cell drag should select 'alpha', got {sel:?}"));
        }

        // 5. Shift-click at the end of "delta" (col 21) extends the existing
        //    selection from the old anchor.
        Self::spin(gap);
        Self::send_click(view, win_num, pt(21.8, 0.5), NSEventModifierFlags::Shift);
        let sel = selection();
        if sel.as_deref() != Some("alpha beta-gamma delta") {
            fail(format!(
                "shift-click should extend to 'alpha beta-gamma delta', got {sel:?}"
            ));
        }

        // 6. Edge autoscroll: fill scrollback with numbered markers, press
        //    mid-screen, park the drag at the very top edge (ypos 0 ≤ the 1px
        //    autoscroll buffer), and let the pace ticks scroll + extend.
        let (_, rows) = controller
            .surface_grid(tab, surface)
            .unwrap_or_else(|| fail("no grid for autoscroll scenario".into()));
        let mut content = String::new();
        for i in 0..80u32 {
            content.push_str(&format!("SCROLLMARK-{i:03}\r\n"));
        }
        controller.feed_surface_output(tab, surface, content.as_bytes());
        Self::spin(gap.max(0.2));
        let press_pt = pt(2.5, 5.5);
        let park_pt = pt(2.5, 0.0);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseDown, press_pt, none);
        Self::send_mouse(view, win_num, NSEventType::LeftMouseDragged, park_pt, none);
        Self::spin(0.6); // ~36 pace ticks at 60Hz, one row each
        let offset = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);
        if offset == 0 {
            fail("a drag parked at the top edge did not autoscroll the viewport".into());
        }
        let sel = selection().unwrap_or_default();
        let first = sel.lines().next().unwrap_or("");
        // The selection's top line starts at the parked drag *column* (a
        // backward cell selection's end point), so it can begin mid-marker
        // (e.g. "ROLLMARK-021" from column 2) — match the marker tail and
        // parse the trailing index.
        if !first.contains("ROLLMARK-") {
            fail(format!(
                "autoscrolled selection's top line should be a marker, got {first:?}"
            ));
        }
        let digits: String = {
            let tail: Vec<char> = first
                .trim_end()
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            tail.into_iter().rev().collect()
        };
        let first_idx: u32 = digits.parse().unwrap_or_else(|_| {
            fail(format!(
                "autoscrolled selection's top marker index unparsable, got {first:?}"
            ))
        });
        // Markers visible at press time start around 80 - rows; the selection
        // must have reached strictly above that (history content).
        let top_visible_at_press = 80u32.saturating_sub(rows as u32);
        if first_idx >= top_visible_at_press {
            fail(format!(
                "autoscroll should extend the selection into scrollback (top \
                 selected marker {first_idx}, viewport top at press ~{top_visible_at_press})"
            ));
        }
        // Release stops the autoscroll: the offset must hold steady.
        Self::send_mouse(view, win_num, NSEventType::LeftMouseUp, park_pt, none);
        let off_a = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);
        Self::spin(0.25);
        let off_b = controller
            .surface_scrollback_offset(tab, surface)
            .unwrap_or(0);
        if off_a != off_b {
            fail(format!(
                "autoscroll should stop on release (offset {off_a} → {off_b})"
            ));
        }

        println!(
            "OK: selection smoke — double-click selected the word, triple-click \
             the line, a fresh click cleared, press-drag-release selected by cell \
             ('alpha'), shift-click extended to the full line, and an edge-parked \
             drag autoscrolled {offset} rows into scrollback (top selected marker \
             {first_idx}), stopping on release."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_wordchars_smoke(&self) {
        self.schedule_selector(0.5, sel!(ghosttyWordCharsSmoke:));
    }

    /// `selection-word-chars` + `click-repeat-interval` config smoke. Launched
    /// with `selection-word-chars = " -"` (hyphen is a boundary) and
    /// `click-repeat-interval = 1234`: double-clicking "beta-gamma" then selects
    /// only "beta" — the inverse of the default-config selection smoke, where the
    /// hyphen is *not* a boundary and the word is "beta-gamma" — and the resolved
    /// click interval matches the config. Exits 0/1.
    pub(super) fn run_wordchars_smoke(&self) {
        let mtm = self.mtm();
        let controller = &self.ivars().controller;
        let fail = wordchars_fail;

        // 1. click-repeat-interval flowed into the resolved mouse interval.
        if controller.mouse_interval() != std::time::Duration::from_millis(1234) {
            fail(format!(
                "click-repeat-interval=1234 should set the mouse interval; got {:?}",
                controller.mouse_interval()
            ));
        }

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at wordchars smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at wordchars smoke start".into());
        };
        let app = NSApplication::sharedApplication(mtm);
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);
        let view = controller
            .surface_view(tab, surface)
            .unwrap_or_else(|| fail("no view for the focused surface".into()));
        let view = &*view;

        controller.feed_surface_output(tab, surface, b"\x1b[2J\x1b[H");
        controller.feed_surface_output(tab, surface, b"alpha beta-gamma delta\r\n");
        Self::spin(0.1);

        let pt = |col: f64, row: f64| {
            controller
                .surface_cell_window_point(tab, surface, col, row)
                .unwrap_or_else(|| fail("cell → window point mapping failed".into()))
        };
        let none = NSEventModifierFlags::empty();

        // 2. Double-click the middle of "beta" (cols 6..9). With `-` now a
        //    boundary, the word stops at the hyphen → "beta".
        let word_pt = pt(7.5, 0.5);
        Self::send_click(view, win_num, word_pt, none);
        Self::send_click(view, win_num, word_pt, none);
        let sel = controller.surface_selection_string(tab, surface);
        if sel.as_deref() != Some("beta") {
            fail(format!(
                "with selection-word-chars including '-', double-click should select \
                 'beta' (hyphen is a boundary); got {sel:?}"
            ));
        }

        println!(
            "OK: wordchars smoke — click-repeat-interval set the mouse interval to \
             1234ms, and selection-word-chars made '-' a boundary so a double-click \
             selected 'beta' rather than 'beta-gamma'."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_mouseshift_smoke(&self) {
        self.schedule_selector(0.5, sel!(ghosttyMouseShiftSmoke:));
    }

    /// `mouse-shift-capture` config smoke. Launched with
    /// `mouse-shift-capture = always`: with a program that has mouse reporting on
    /// (`CSI ?1000h`), a shift-drag does *not* select (shift is captured by the
    /// program instead of overriding reporting) — whereas the default config
    /// would select. A control drag with reporting off still selects, proving the
    /// selection machinery is live and it's the config gating shift. Exits 0/1.
    pub(super) fn run_mouseshift_smoke(&self) {
        let mtm = self.mtm();
        let controller = &self.ivars().controller;
        let fail = mouseshift_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at mouse-shift smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at mouse-shift smoke start".into());
        };
        let app = NSApplication::sharedApplication(mtm);
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);
        let view = controller
            .surface_view(tab, surface)
            .unwrap_or_else(|| fail("no view for the focused surface".into()));
        let view = &*view;

        let pt = |col: f64, row: f64| {
            controller
                .surface_cell_window_point(tab, surface, col, row)
                .unwrap_or_else(|| fail("cell → window point mapping failed".into()))
        };
        let shift = NSEventModifierFlags::Shift;
        let none = NSEventModifierFlags::empty();
        let drag = |from: NSPoint, to: NSPoint, mods: NSEventModifierFlags| {
            Self::send_mouse(view, win_num, NSEventType::LeftMouseDown, from, mods);
            Self::send_mouse(view, win_num, NSEventType::LeftMouseDragged, to, mods);
            Self::send_mouse(view, win_num, NSEventType::LeftMouseUp, to, mods);
        };

        // 1. Enable mouse reporting + lay down a word to drag over.
        controller.feed_surface_output(tab, surface, b"\x1b[?1000h\x1b[2J\x1b[HSELECTME");
        Self::spin(0.15);

        // With mouse-shift-capture=always + reporting on, a shift-drag is captured
        // by the program → no selection is made.
        drag(pt(0.2, 0.5), pt(7.8, 0.5), shift);
        if controller.surface_has_selection(tab, surface) {
            fail(
                "with mouse-shift-capture=always a shift-drag under reporting should \
                  NOT select (shift is captured by the program)"
                    .into(),
            );
        }

        // 2. Control: disable reporting; a plain drag now selects, proving the
        //    machinery works and it was the config gating shift above.
        controller.feed_surface_output(tab, surface, b"\x1b[?1000l");
        Self::spin(0.1);
        drag(pt(0.2, 0.5), pt(7.8, 0.5), none);
        if !controller.surface_has_selection(tab, surface) {
            fail("a plain drag with reporting off should select (control)".into());
        }

        println!(
            "OK: mouse-shift smoke — mouse-shift-capture=always let the program \
             capture a shift-drag under mouse reporting (no selection), while a \
             plain drag with reporting off still selected."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_clearcopy_smoke(&self) {
        self.schedule_selector(0.5, sel!(ghosttyClearCopySmoke:));
    }

    /// `selection-clear-on-copy` config smoke. Launched with `copy-on-select =
    /// true` + `selection-clear-on-copy = true`: a drag selection (copied via
    /// copy-on-select) stays visible — clear-on-copy excludes copy-on-select —
    /// but an explicit Copy (`copy_to_clipboard` / menu) then clears it. Exits
    /// 0/1.
    pub(super) fn run_clearcopy_smoke(&self) {
        let mtm = self.mtm();
        let controller = &self.ivars().controller;
        let fail = clearcopy_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at clear-copy smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at clear-copy smoke start".into());
        };
        let app = NSApplication::sharedApplication(mtm);
        let win_num: isize = app
            .keyWindow()
            .or_else(|| controller.active_window())
            .map(|w| w.windowNumber())
            .unwrap_or(0);
        let view = controller
            .surface_view(tab, surface)
            .unwrap_or_else(|| fail("no view for the focused surface".into()));
        let view = &*view;
        let pt = |col: f64, row: f64| {
            controller
                .surface_cell_window_point(tab, surface, col, row)
                .unwrap_or_else(|| fail("cell → window point mapping failed".into()))
        };
        let none = NSEventModifierFlags::empty();

        controller.feed_surface_output(tab, surface, b"\x1b[2J\x1b[HSELECTME");
        Self::spin(0.15);

        // 1. Copy-on-select drag: selects + copies, but the selection stays
        //    (clear-on-copy does not apply to copy-on-select).
        Self::send_mouse(
            view,
            win_num,
            NSEventType::LeftMouseDown,
            pt(0.2, 0.5),
            none,
        );
        Self::send_mouse(
            view,
            win_num,
            NSEventType::LeftMouseDragged,
            pt(7.8, 0.5),
            none,
        );
        Self::send_mouse(view, win_num, NSEventType::LeftMouseUp, pt(7.8, 0.5), none);
        if !controller.surface_has_selection(tab, surface) {
            fail("copy-on-select drag should leave the selection visible".into());
        }

        // 2. Explicit Copy (the `copy_to_clipboard` action) clears it.
        controller.perform_menu_action(&qwertty_term_input::binding::Action::CopyToClipboard(
            qwertty_term_input::binding::action::CopyToClipboard::Mixed,
        ));
        Self::spin(0.1);
        if controller.surface_has_selection(tab, surface) {
            fail(
                "selection-clear-on-copy should clear the selection after an \
                  explicit copy"
                    .into(),
            );
        }

        println!(
            "OK: clear-copy smoke — copy-on-select kept the selection, and an \
             explicit copy cleared it (selection-clear-on-copy=true)."
        );
        std::process::exit(0);
    }

    /// Schedule the window-chrome smoke: let the first shell settle, then run.
    pub(super) fn schedule_windowchrome_smoke(&self) {
        self.schedule_selector(0.6, sel!(ghosttyWindowChromeSmoke:));
    }

    /// Window-chrome smoke. Launch with `--window-show-tab-bar=always
    /// --window-subtitle=working-directory --window-new-tab-position=end
    /// --window-step-resize=true --macos-window-shadow=false
    /// --macos-window-buttons=hidden --window-theme=dark`. Asserts, in one
    /// window session:
    ///
    /// 1. the first window's tabbing mode is `.preferred` (`show-tab-bar=always`
    ///    forces the tab bar on even with a single tab);
    /// 2. `macos-window-shadow=false` → the window casts no shadow;
    /// 3. `macos-window-buttons=hidden` → the traffic-light buttons are hidden;
    /// 4. `window-step-resize=true` → the content resize increments are the cell
    ///    size (both > 1 point, not the 1×1 pixel default);
    /// 5. `window-theme=dark` → the window's appearance is darkAqua;
    /// 6. after an OSC 7 cwd report, the window subtitle tracks that directory
    ///    (`window-subtitle=working-directory`);
    /// 7. a new tab opened while an *earlier* tab is active still lands at the
    ///    END of the group (`window-new-tab-position=end`) — the assertion that
    ///    distinguishes `end` from `current`.
    ///
    /// Exits 0/1.
    pub(super) fn run_windowchrome_smoke(&self) {
        let mtm = self.mtm();
        let controller = &self.ivars().controller;
        let fail = windowchrome_fail;

        let Some(tab_a) = controller.active_tab() else {
            fail("no active tab at window-chrome smoke start".into());
        };
        let Some(surface_a) = controller.active_focused_surface() else {
            fail("no focused surface at window-chrome smoke start".into());
        };
        let Some(win_a) = controller.active_window() else {
            fail("no active window at window-chrome smoke start".into());
        };

        // 1. window-show-tab-bar=always → the window's tabbing mode is .preferred.
        let mode = win_a.tabbingMode();
        if mode != NSWindowTabbingMode::Preferred {
            fail(format!(
                "window-show-tab-bar=always should set tabbingMode=.preferred, got {mode:?}"
            ));
        }

        // 2. macos-window-shadow=false → the window casts no shadow.
        if win_a.hasShadow() {
            fail("macos-window-shadow=false should clear NSWindow.hasShadow".into());
        }

        // 3. macos-window-buttons=hidden → all three standard buttons are hidden.
        for (button, name) in [
            (objc2_app_kit::NSWindowButton::CloseButton, "close"),
            (
                objc2_app_kit::NSWindowButton::MiniaturizeButton,
                "miniaturize",
            ),
            (objc2_app_kit::NSWindowButton::ZoomButton, "zoom"),
        ] {
            match win_a.standardWindowButton(button) {
                Some(b) if b.isHidden() => {}
                Some(_) => fail(format!(
                    "macos-window-buttons=hidden should hide the {name} button"
                )),
                None => {}
            }
        }

        // 4. window-step-resize=true → content resize increments are the cell
        //    size (both > 1 point, distinct from the 1×1 pixel default).
        let inc = win_a.contentResizeIncrements();
        if inc.width <= 1.0 || inc.height <= 1.0 {
            fail(format!(
                "window-step-resize=true should set cell-sized resize increments, got \
                 {}×{}",
                inc.width, inc.height
            ));
        }

        // 5. window-theme=dark → the window's appearance is darkAqua.
        {
            use objc2_app_kit::NSAppearanceCustomization;
            let appearance_name = win_a
                .appearance()
                .map(|a| a.name().to_string())
                .unwrap_or_default();
            if !appearance_name.to_lowercase().contains("dark") {
                fail(format!(
                    "window-theme=dark should set a darkAqua appearance, got {appearance_name:?}"
                ));
            }
        }

        // 6. window-subtitle=working-directory → feed OSC 7 and assert the
        //    subtitle tracks the reported cwd (applied on the next pace tick).
        let dir = "/private/tmp/qwertty-chrome-smoke";
        controller.feed_surface_output(
            tab_a,
            surface_a,
            format!("\x1b]7;file://localhost{dir}\x07").as_bytes(),
        );
        Self::spin(0.25);
        let subtitle = win_a.subtitle().to_string();
        if subtitle != dir {
            fail(format!(
                "window-subtitle=working-directory should set the subtitle to the \
                 cwd {dir:?}, got {subtitle:?}"
            ));
        }

        // 7. window-new-tab-position=end: open tab B, refocus A, then open tab
        //    C. With `end`, C joins after the LAST tab (B), so the group order
        //    is [A, B, C] and C's window is last. (`current` would insert C
        //    right after A, making B last instead.)
        if controller.new_tab_in(tab_a).is_none() {
            fail("failed to open tab B".into());
        }
        Self::spin(0.15);
        // Refocus tab A (cmd+1 selects the first tab in the group).
        Self::send_key_equiv(controller, mtm, KEYCODE_1, TAB_MOD_CMD);
        Self::spin(0.1);
        if controller.new_tab_in(tab_a).is_none() {
            fail("failed to open tab C".into());
        }
        Self::spin(0.15);
        let Some(win_c) = controller.active_window() else {
            fail("no active window after opening tab C".into());
        };
        let group = win_a
            .tabGroup()
            .unwrap_or_else(|| fail("tab A has no tab group after opening tabs".into()));
        let count = group.windows().count();
        if count != 3 {
            fail(format!("expected 3 tabs in the group, saw {count}"));
        }
        let last = group
            .windows()
            .iter()
            .last()
            .unwrap_or_else(|| fail("empty tab group".into()));
        if last.windowNumber() != win_c.windowNumber() {
            fail(format!(
                "window-new-tab-position=end should place the new tab last; last \
                 group window #{} != new tab window #{}",
                last.windowNumber(),
                win_c.windowNumber()
            ));
        }

        // 8. VT config toggle wiring (`title-report`): the smoke runs with the
        //    default config (title-report unset → false), so the app must have
        //    called `set_title_reporting(false)` on the surface's engine,
        //    overriding the engine's libghostty-vt parity default of *true*.
        //    Feed `CSI 21 t` (window-title report) and assert the engine emits
        //    NO reply — if the wiring were missing, the default-true engine
        //    would answer `ESC ] l … ST` (upstream `Surface.zig:983`).
        //    Drain first to clear any startup replies, then query.
        let _ = controller.take_surface_reply(tab_a, surface_a);
        controller.feed_surface_output(tab_a, surface_a, b"\x1b[21t");
        let reply = controller.take_surface_reply(tab_a, surface_a);
        if !reply.is_empty() {
            fail(format!(
                "title-report defaults false, so CSI 21 t must produce no reply; the \
                 app did not override the engine's parity default (got {reply:?})"
            ));
        }

        println!(
            "OK: window-chrome smoke — tabbingMode=.preferred (window-show-tab-bar=\
             always), no window shadow (macos-window-shadow=false), buttons hidden \
             (macos-window-buttons=hidden), cell-sized resize increments \
             (window-step-resize=true), darkAqua appearance (window-theme=dark), the \
             subtitle tracked the cwd (window-subtitle=working-directory), a new \
             tab landed at the group end (window-new-tab-position=end), and CSI 21 t \
             was suppressed (title-report=false wired to the engine)."
        );
        std::process::exit(0);
    }

    /// Schedule the title smoke: let the first shell settle, then run.
    pub(super) fn schedule_title_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyTitleSmoke:));
    }

    /// Tab-title smoke: per-tab live titles from OSC 0/2, the update-on-change
    /// path, per-tab isolation, and the ghost-emoji fallback:
    ///
    /// 1. feed `OSC 2 ; TITLE-ALPHA BEL` into tab A's focused engine → its
    ///    window title (= native tab label) reads `TITLE-ALPHA`;
    /// 2. open tab B, feed `TITLE-BETA` → B reads `TITLE-BETA`, A still
    ///    `TITLE-ALPHA` (per-tab isolation);
    /// 3. change A's title again → A updates (set-on-change didn't wedge);
    /// 4. clear B's title (`OSC 2 ; BEL`) and wait out the 500ms grace → B
    ///    falls back to the ghost emoji (upstream
    ///    `SurfaceView_AppKit.swift:286-291`), A untouched.
    ///
    /// Exits 0/1.
    pub(super) fn run_title_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = title_fail;

        let Some(tab_a) = controller.active_tab() else {
            fail("no active tab at title smoke start".into());
        };
        let Some(surface_a) = controller.active_focused_surface() else {
            fail("no focused surface at title smoke start".into());
        };
        let title_of = |tab: TabId| controller.tab_window_title(tab).unwrap_or_default();

        // 1. Live title from OSC 2 (BEL-terminated), polled by the pace tick.
        controller.feed_surface_output(tab_a, surface_a, b"\x1b]2;TITLE-ALPHA\x07");
        Self::spin(0.1);
        if title_of(tab_a) != "TITLE-ALPHA" {
            fail(format!(
                "OSC 2 title did not reach tab A's window title (got {:?})",
                title_of(tab_a)
            ));
        }

        // 2. A second tab owns its own title.
        let Some(tab_b) = controller.new_tab_in(tab_a) else {
            fail("could not open a second tab".into());
        };
        let Some(surface_b) = controller.active_focused_surface() else {
            fail("no focused surface in tab B".into());
        };
        controller.feed_surface_output(tab_b, surface_b, b"\x1b]2;TITLE-BETA\x07");
        Self::spin(0.1);
        if title_of(tab_b) != "TITLE-BETA" {
            fail(format!(
                "OSC 2 title did not reach tab B's window title (got {:?})",
                title_of(tab_b)
            ));
        }
        if title_of(tab_a) != "TITLE-ALPHA" {
            fail(format!(
                "tab B's title leaked into tab A (A now {:?})",
                title_of(tab_a)
            ));
        }

        // 3. A title *change* propagates (set-on-change caching can't wedge).
        controller.feed_surface_output(tab_a, surface_a, b"\x1b]2;TITLE-ALPHA-2\x07");
        Self::spin(0.1);
        if title_of(tab_a) != "TITLE-ALPHA-2" {
            fail(format!(
                "changed OSC 2 title did not propagate to tab A (got {:?})",
                title_of(tab_a)
            ));
        }

        // 4. Clearing the title falls back to the ghost emoji once the 500ms
        //    grace (from tab creation, long since elapsed for B) applies.
        controller.feed_surface_output(tab_b, surface_b, b"\x1b]2;\x07");
        Self::spin(0.65);
        if title_of(tab_b) != "\u{1F47B}" {
            fail(format!(
                "cleared title should fall back to the ghost emoji (got {:?})",
                title_of(tab_b)
            ));
        }
        if title_of(tab_a) != "TITLE-ALPHA-2" {
            fail(format!(
                "fallback on tab B disturbed tab A (A now {:?})",
                title_of(tab_a)
            ));
        }

        println!(
            "OK: title smoke — OSC 2 set each tab's window/tab title live \
             (TITLE-ALPHA / TITLE-BETA, per-tab isolated), a title change \
             propagated, and a cleared title fell back to the ghost emoji \
             after the 500ms grace without disturbing the other tab."
        );
        std::process::exit(0);
    }

    /// Schedule the quick-terminal smoke: let the first window settle, then run.
    pub(super) fn schedule_quickterm_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyQuickTermSmoke:));
    }

    /// Quick-terminal smoke: exercise the dropdown end to end.
    ///
    /// 1. Toggle in → assert it becomes visible, its window frame lands at the
    ///    configured screen edge (== the computed final frame), and its shell
    ///    echoes typed input (a live PTY behind the dropdown).
    /// 2. Toggle out → assert it's no longer visible.
    /// 3. Toggle in again → assert it re-shows (the reuse path, not a fresh
    ///    build), preserving its shell.
    ///
    /// Exits 0/1.
    pub(super) fn run_quickterm_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = quickterm_fail;
        let qt_tab = QUICK_TERMINAL_TAB;
        let qt_surface = SurfaceId(0);

        // 1. Toggle in.
        controller.toggle_quick_terminal();
        Self::spin(0.6); // animation (default 0.2s) + settle
        if !controller.quick_terminal_visible() {
            fail("toggle did not make the quick terminal visible".into());
        }

        // The window frame should have animated to the configured final frame.
        let frame = controller
            .quick_terminal_frame()
            .unwrap_or_else(|| fail("quick terminal has no window frame".into()));
        let target = controller
            .quick_terminal_final_frame()
            .unwrap_or_else(|| fail("quick terminal has no computed final frame".into()));
        let close = |a: f64, b: f64| (a - b).abs() <= 1.5;
        if !(close(frame.0, target.0)
            && close(frame.1, target.1)
            && close(frame.2, target.2)
            && close(frame.3, target.3))
        {
            fail(format!(
                "quick terminal window frame {frame:?} did not reach the configured \
                 position {target:?}"
            ));
        }
        // Default position is `top`: the window's top edge sits at the screen's
        // visible top and it spans the full visible width — sanity-check the
        // shape so a wrong-axis regression is caught, not just "some frame".
        if frame.2 < 200.0 || frame.3 < 100.0 {
            fail(format!(
                "quick terminal frame looks degenerate (w={}, h={})",
                frame.2, frame.3
            ));
        }

        // The dropdown hosts a live shell: type a command and assert the echo.
        controller.write_to_surface(qt_tab, qt_surface, b"echo QTLIVEMARKER\r");
        Self::spin(1.0);
        let screen = controller
            .surface_screen_text(qt_tab, qt_surface)
            .unwrap_or_default();
        if !screen.contains("QTLIVEMARKER") {
            fail(format!(
                "quick terminal shell did not echo typed input (marker absent).\n\
                 --- screen ---\n{screen}"
            ));
        }

        // 2. Toggle out.
        controller.toggle_quick_terminal();
        Self::spin(0.6);
        if controller.quick_terminal_visible() {
            fail("second toggle did not hide the quick terminal".into());
        }

        // 3. Toggle back in (reuse path): still the same surface, re-shown.
        controller.toggle_quick_terminal();
        Self::spin(0.6);
        if !controller.quick_terminal_visible() {
            fail("third toggle did not re-show the quick terminal".into());
        }
        // The reused shell still holds its scrollback (the earlier marker).
        let screen = controller
            .surface_screen_text(qt_tab, qt_surface)
            .unwrap_or_default();
        if !screen.contains("QTLIVEMARKER") {
            fail("re-shown quick terminal lost its shell/scrollback (marker gone)".into());
        }

        println!(
            "OK: quick-terminal smoke — toggle showed the dropdown at the configured \
             top edge (frame {frame:?}), its shell echoed typed input, toggling hid \
             it, and toggling again re-showed the same live surface."
        );
        std::process::exit(0);
    }

    /// Schedule the bell smoke: let the first window settle, then run.
    pub(super) fn schedule_bell_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyBellSmoke:));
    }

    /// Bell smoke: feed a BEL into the focused pane's engine and assert the
    /// tab's title shows the 🔔 indicator (default `bell-features` includes
    /// `title`), then that refocusing the window clears it. Exits 0/1.
    pub(super) fn run_bell_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = bell_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at bell smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at bell smoke start".into());
        };

        // No bell yet.
        if controller.tab_bell_ringing(tab) {
            fail("bell indicator was set before any BEL".into());
        }

        // Feed a BEL straight into the engine, then tick so the pump drains it
        // and marks the tab. Drive the tick directly (deterministic) plus a
        // short spin so the title `setTitle` lands.
        controller.feed_surface_output(tab, surface, b"\x07");
        controller.tick_once();
        Self::spin(0.1);

        if !controller.tab_bell_ringing(tab) {
            fail("a BEL did not set the tab bell indicator".into());
        }
        let title = controller.tab_window_title(tab).unwrap_or_default();
        if !title.starts_with("🔔") {
            fail(format!(
                "bell did not add the 🔔 title indicator (title {title:?})"
            ));
        }

        // Refocusing the window (windowDidBecomeKey) clears the bell.
        controller.tab_window_focus(tab, true);
        controller.tick_once();
        Self::spin(0.1);
        if controller.tab_bell_ringing(tab) {
            fail("refocusing the window did not clear the bell indicator".into());
        }
        let title = controller.tab_window_title(tab).unwrap_or_default();
        if title.starts_with("🔔") {
            fail(format!(
                "bell 🔔 title indicator persisted after refocus (title {title:?})"
            ));
        }

        // So does typing, since the window may have been focused all along.
        controller.feed_surface_output(tab, surface, b"\x07");
        controller.tick_once();
        if !controller.tab_bell_ringing(tab) {
            fail("a second BEL did not set the tab bell indicator".into());
        }
        controller.send_text_to_surface(tab, surface, "x");
        if controller.tab_bell_ringing(tab) {
            fail("typing did not clear the bell indicator".into());
        }

        println!(
            "OK: bell smoke — a BEL set the tab's 🔔 title indicator (default \
             bell-features attention+title), and refocusing the window or typing cleared it."
        );
        std::process::exit(0);
    }

    /// Schedule the mouse smoke: let the first window settle, then run.
    pub(super) fn schedule_mouse_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyMouseSmoke:));
    }

    /// Mouse-behaviors smoke: assert the right-click context menu's contents
    /// for the focused pane, then that its Split Right / Close Pane items
    /// actually split and collapse the tab. Exits 0/1.
    pub(super) fn run_mouse_smoke(&self) {
        use crate::context_menu::ContextAction;
        let controller = &self.ivars().controller;
        let fail = mouse_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at mouse smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at mouse smoke start".into());
        };

        // Right-click shows the context menu by default.
        if controller.right_click_action() != crate::context_menu::RightClickAction::ContextMenu {
            fail("default right-click-action should be context-menu".into());
        }

        // Menu contents with no selection: no Copy.
        let titles = controller.context_menu_titles(tab, surface);
        let expected = vec![
            "Paste",
            "Select All",
            "Find…",
            "---",
            "Split Right",
            "Split Left",
            "Split Down",
            "Split Up",
            "---",
            "Close Pane",
            "---",
            "Clear Screen",
            "Reset Terminal",
        ];
        if titles != expected {
            fail(format!(
                "context menu (no selection) items {titles:?} != expected {expected:?}"
            ));
        }

        // One pane to start.
        if controller.active_surface_count() != Some(1) {
            fail(format!(
                "expected 1 pane at start, saw {:?}",
                controller.active_surface_count()
            ));
        }

        // Invoke "Split Right" from the context menu → 2 panes.
        controller.context_menu_action(tab, surface, ContextAction::SplitRight);
        Self::spin(0.3);
        if controller.active_surface_count() != Some(2) {
            fail(format!(
                "Split Right from the context menu did not create a 2nd pane (saw {:?})",
                controller.active_surface_count()
            ));
        }

        // The new pane is focused; "Close Pane" collapses back to 1.
        let Some(new_surface) = controller.active_focused_surface() else {
            fail("no focused surface after split".into());
        };
        controller.context_menu_action(tab, new_surface, ContextAction::ClosePane);
        Self::spin(0.3);
        if controller.active_surface_count() != Some(1) {
            fail(format!(
                "Close Pane from the context menu did not collapse the split (saw {:?})",
                controller.active_surface_count()
            ));
        }

        println!(
            "OK: mouse smoke — right-click context menu showed Paste/splits/Close (Copy \
             gated on selection), and its Split Right / Close Pane items split then \
             collapsed the tab."
        );
        std::process::exit(0);
    }

    /// Schedule the clipboard smoke: let the child settle, then run.
    pub(super) fn schedule_clipboard_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyClipboardSmoke:));
    }

    /// Clipboard-hardening smoke: paste-protection classification + gating, and
    /// selection-clear-on-typing. Runs against a `cat` child (set via
    /// `QWERTTY_TERM_COMMAND`) so pastes echo deterministically and no shell
    /// enables bracketed paste. Exits 0/1.
    pub(super) fn run_clipboard_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = clipboard_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at clipboard smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at clipboard smoke start".into());
        };

        // 1. Classification: a multiline paste is unsafe; a single line is safe.
        if !controller.paste_is_unsafe(tab, surface, "rm -rf /\nyes") {
            fail("a multiline paste should be classified unsafe".into());
        }
        if controller.paste_is_unsafe(tab, surface, "ls -la") {
            fail("a single-line paste should be classified safe".into());
        }

        // 2. Gating: decline an unsafe paste → it never reaches the pty (cat
        //    would otherwise echo it). Then confirm one → it does.
        controller.set_paste_confirm_hook(Some(false));
        controller.paste_text_for_test(tab, surface, "DECLINEDMARK\nrest");
        Self::spin(0.6);
        let screen = controller
            .surface_screen_text(tab, surface)
            .unwrap_or_default();
        if screen.contains("DECLINEDMARK") {
            fail(format!(
                "a declined unsafe paste still reached the pty (marker present).\n\
                 --- screen ---\n{screen}"
            ));
        }

        controller.set_paste_confirm_hook(Some(true));
        controller.paste_text_for_test(tab, surface, "CONFIRMEDMARK\nrest");
        Self::spin(0.8);
        let screen = controller
            .surface_screen_text(tab, surface)
            .unwrap_or_default();
        if !screen.contains("CONFIRMEDMARK") {
            fail(format!(
                "a confirmed unsafe paste did not reach the pty (marker absent).\n\
                 --- screen ---\n{screen}"
            ));
        }

        // 3. selection-clear-on-typing: make a selection, then type → cleared.
        controller.feed_surface_output(tab, surface, b"\r\nSELECTME\r\n");
        Self::spin(0.2);
        controller.smoke_select_row0(tab, surface, 4);
        if !controller.surface_has_selection(tab, surface) {
            fail("failed to create a selection for the clear-on-typing check".into());
        }
        // Typed text (the IME-commit path) clears the selection.
        controller.send_text_to_surface(tab, surface, "x");
        if controller.surface_has_selection(tab, surface) {
            fail("typing did not clear the selection (selection-clear-on-typing)".into());
        }

        // 4. OSC 52 text reaches the clipboard, which is a private one in a smoke. The prompts are
        //    tested in `program_clipboard`, without a window.
        controller.feed_surface_output(tab, surface, b"\x1b]52;c;aGVsbG8=\x07");
        Self::spin(0.3);
        let copied = crate::clipboard::read();
        // Turning it off in the config works without a restart.
        controller.apply_config(&crate::config::Config {
            clipboard_write: Some("deny".into()),
            clipboard_paste_protection: false,
            ..Default::default()
        });
        if controller.paste_is_unsafe(tab, surface, "rm -rf /\nyes") {
            fail("a reload did not turn clipboard-paste-protection off".into());
        }
        controller.feed_surface_output(tab, surface, b"\x1b]52;c;Ynll\x07");
        Self::spin(0.3);
        let denied = crate::clipboard::read();
        for (text, when) in [(copied, "OSC 52"), (denied, "clipboard-write = \"deny\"")] {
            if text.as_deref() != Some("hello") {
                fail(format!("after {when} the clipboard had {text:?}"));
            }
        }

        println!(
            "OK: clipboard smoke — OSC 52 copied its text as clipboard-write allows, \
             paste-protection classified a multiline paste unsafe \
             (declined paste never reached the pty; confirmed one did), and typing \
             cleared the selection."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_windowstate_smoke(&self) {
        // Give AppKit time to place + first-layout the window before probing.
        self.schedule_selector(0.7, sel!(ghosttyWindowStateSmoke:));
    }

    /// Window-state smoke: with `window-width`/`window-height` configured (the
    /// harness writes a temp config), assert the first window's live grid
    /// equals the requested cell count — proving the initial geometry override
    /// took effect end-to-end (config → Controller → `setContentSize`). Exits
    /// 0/1.
    pub(super) fn run_windowstate_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = windowstate_fail;

        let Some((cfg_cols, cfg_rows)) = controller.configured_initial_cells() else {
            fail(
                "no initial window geometry configured — the smoke harness must set \
                 window-width/window-height in a temp QWERTTY_TERM_CONFIG_DIR."
                    .into(),
            );
        };
        let Some(tab) = controller.active_tab() else {
            fail("no active tab at window-state smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at window-state smoke start".into());
        };

        // Let the window settle (place + backing-scale correction + relayout).
        Self::spin(0.4);

        let Some((cols, rows)) = controller.surface_grid(tab, surface) else {
            fail("could not read the surface grid".into());
        };

        // The grid is derived from the content area / cell size; if the initial
        // geometry took effect the fit rounds back to the configured cells. Allow
        // a ±1 cell slack for sub-pixel content-rect rounding.
        let (want_c, want_r) = (cfg_cols as i64, cfg_rows as i64);
        let (got_c, got_r) = (cols as i64, rows as i64);
        if (got_c - want_c).abs() > 1 || (got_r - want_r).abs() > 1 {
            fail(format!(
                "the first window did not honor the configured initial geometry: \
                 requested {want_c}x{want_r} cells but the live grid is {got_c}x{got_r} \
                 (more than 1 cell off). The window-width/-height override did not \
                 reach setContentSize on the first window."
            ));
        }

        println!(
            "OK: window-state smoke — the first window honored the configured initial \
             geometry (requested {want_c}x{want_r} cells; live grid {got_c}x{got_r})."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_notify_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyNotifySmoke:));
    }

    /// Desktop-notification smoke: feed OSC 9 and OSC 777 to the focused
    /// surface and assert each is parsed, drained, gated, throttled, and
    /// delivered (observed via `last_delivered_notification`). Real OS delivery
    /// needs a bundle (ADR 0003); this asserts the end-to-end plumbing up to the
    /// delivery seam. Exits 0/1.
    pub(super) fn run_notify_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = notify_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at notify smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at notify smoke start".into());
        };

        // 1. OSC 9: the whole payload is the body; title is empty.
        controller.feed_surface_output(tab, surface, b"\x1b]9;build finished\x07");
        Self::spin(0.4);
        match controller.last_delivered_notification() {
            Some((title, body)) if title.is_empty() && body == "build finished" => {}
            other => fail(format!(
                "OSC 9 notification did not reach the delivery seam as (\"\", \
                 \"build finished\"); got {other:?}"
            )),
        }

        // 2. OSC 777;notify;Title;Body after the 1s global throttle window.
        Self::spin(1.1);
        controller.feed_surface_output(
            tab,
            surface,
            b"\x1b]777;notify;Deploy;the release is live\x07",
        );
        Self::spin(0.4);
        match controller.last_delivered_notification() {
            Some((title, body)) if title == "Deploy" && body == "the release is live" => {}
            other => fail(format!(
                "OSC 777 notification did not reach the delivery seam as \
                 (\"Deploy\", \"the release is live\"); got {other:?}"
            )),
        }

        println!(
            "OK: notify smoke — OSC 9 and OSC 777 desktop notifications parsed, drained, \
             gated, throttled, and delivered to the notification seam."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_notifycmd_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyNotifyCmdSmoke:));
    }

    /// Command-finish smoke (`notify-on-command-finish`): feed OSC 133 `C`/`D`
    /// marks and assert the app times the command and delivers the right
    /// finish notification (title by exit status). The harness configures
    /// `always` + `notify` action + `after = 0` so focus/threshold don't gate.
    /// Exits 0/1.
    pub(super) fn run_notifycmd_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = notifycmd_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at notifycmd smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at notifycmd smoke start".into());
        };

        // A successful command: C … (time passes) … D;0.
        controller.feed_surface_output(tab, surface, b"\x1b]133;C\x07");
        Self::spin(0.3);
        controller.feed_surface_output(tab, surface, b"\x1b]133;D;0\x07");
        Self::spin(0.4);
        match controller.last_delivered_notification() {
            Some((title, body)) if title == "Command Succeeded" && body.contains("code 0") => {}
            other => fail(format!(
                "a finished (exit 0) command did not deliver a \"Command Succeeded\" \
                 notification; got {other:?}"
            )),
        }

        // A failed command after the 1s throttle window: C … D;3.
        Self::spin(1.1);
        controller.feed_surface_output(tab, surface, b"\x1b]133;C\x07");
        Self::spin(0.3);
        controller.feed_surface_output(tab, surface, b"\x1b]133;D;3\x07");
        Self::spin(0.4);
        match controller.last_delivered_notification() {
            Some((title, body)) if title == "Command Failed" && body.contains("code 3") => {}
            other => fail(format!(
                "a finished (exit 3) command did not deliver a \"Command Failed\" \
                 notification; got {other:?}"
            )),
        }

        println!(
            "OK: notifycmd smoke — OSC 133 command boundaries timed a command and \
             delivered the exit-status finish notification (succeeded + failed)."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_progress_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyProgressSmoke:));
    }

    /// Progress-bar smoke (OSC 9;4): feed set/error/remove reports and assert
    /// the app parses, drains, gates (`progress-style`), and tracks the derived
    /// display state (fraction + category), clearing on `remove`. Exits 0/1.
    pub(super) fn run_progress_smoke(&self) {
        use crate::progress::ProgressCategory;
        let controller = &self.ivars().controller;
        let fail = progress_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at progress smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at progress smoke start".into());
        };

        // 1. Set 50% → a determinate normal bar at 0.5.
        controller.feed_surface_output(tab, surface, b"\x1b]9;4;1;50\x07");
        Self::spin(0.2);
        match controller.surface_progress(tab, surface) {
            Some(d)
                if d.category == ProgressCategory::Normal
                    && !d.indeterminate
                    && (d.fraction - 0.5).abs() < 1e-6 => {}
            other => fail(format!(
                "set 50% did not yield a 0.5 normal bar; got {other:?}"
            )),
        }

        // 2. Error 90% → a red bar at 0.9.
        controller.feed_surface_output(tab, surface, b"\x1b]9;4;2;90\x07");
        Self::spin(0.2);
        match controller.surface_progress(tab, surface) {
            Some(d) if d.category == ProgressCategory::Error && (d.fraction - 0.9).abs() < 1e-6 => {
            }
            other => fail(format!(
                "error 90% did not yield a 0.9 error bar; got {other:?}"
            )),
        }

        // 3. Remove → the bar clears.
        controller.feed_surface_output(tab, surface, b"\x1b]9;4;0\x07");
        Self::spin(0.2);
        if let Some(d) = controller.surface_progress(tab, surface) {
            fail(format!("remove did not clear the progress bar; got {d:?}"));
        }

        println!(
            "OK: progress smoke — OSC 9;4 set/error/remove parsed, drained, gated, and \
             tracked as a progress-bar display state (0.5 normal → 0.9 error → cleared)."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_confirmclose_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyConfirmCloseSmoke:));
    }

    /// Confirm-close smoke: drive the OSC 133 prompt state and assert
    /// `confirm-close-surface` (default `true`) needs confirmation only when a
    /// process is running (or shell integration is absent), and that the modal
    /// answer gates the close. Exits 0/1.
    pub(super) fn run_confirmclose_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = confirmclose_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at confirm-close smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at confirm-close smoke start".into());
        };

        // 1. No shell integration yet → cursor is in the `output` state, so the
        //    default (`true`) errs toward confirming.
        if !controller.tab_needs_confirm_close(tab) {
            fail("with no shell integration the default should need confirmation".into());
        }

        // 2. Mark a prompt (OSC 133 A then B) → at a prompt → no confirmation.
        controller.feed_surface_output(tab, surface, b"\x1b]133;A\x07\x1b]133;B\x07");
        Self::spin(0.2);
        if controller.tab_needs_confirm_close(tab) {
            fail("at a shell prompt, closing should not need confirmation".into());
        }

        // 3. A command starts producing output (OSC 133 C) → running → confirm.
        controller.feed_surface_output(tab, surface, b"\x1b]133;C\x07");
        Self::spin(0.2);
        if !controller.tab_needs_confirm_close(tab) {
            fail("a running command should need close confirmation".into());
        }

        // 4. The modal answer gates the close (non-destructive check): "Cancel"
        //    vetoes, "Close" proceeds.
        controller.set_close_confirm_hook(Some(false));
        if controller.would_confirm_close_surface(tab, surface) {
            fail("cancelling the confirmation should veto the close".into());
        }
        controller.set_close_confirm_hook(Some(true));
        if !controller.would_confirm_close_surface(tab, surface) {
            fail("confirming should let the close proceed".into());
        }

        // 5. Quitting asks about the same programs, and Cancel keeps the app open.
        if controller.tabs_to_confirm_quit() != [tab] {
            fail("quitting should ask about the running command".into());
        }
        controller.set_close_confirm_hook(Some(false));
        if controller.confirm_quit() {
            fail("cancelling should keep the app open".into());
        }
        controller.feed_surface_output(tab, surface, b"\x1b]133;A\x07\x1b]133;B\x07");
        Self::spin(0.2);
        if !controller.confirm_quit() {
            fail("at a shell prompt, quitting should not ask".into());
        }

        println!(
            "OK: confirm-close smoke — confirm-close-surface needs confirmation only when a \
             process is running (or shell integration is absent), and the modal answer \
             gates the close."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_resize_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyResizeSmoke:));
    }

    /// Resize-overlay smoke: with `resize-overlay = always` + a short duration
    /// configured, resize the window and assert the `cols ⨯ rows` HUD shows the
    /// new grid, then auto-clears after its duration. Exits 0/1.
    pub(super) fn run_resize_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = resize_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at resize smoke start".into());
        };

        // No overlay before any resize.
        if controller.tab_resize_overlay_text(tab).is_some() {
            fail("the overlay should not be shown before any resize".into());
        }

        // Resize the window; the HUD should show the new grid.
        let Some((_tab, cols, rows)) = controller.smoke_resize_active_window(-80.0, -60.0) else {
            fail("failed to resize the active window".into());
        };
        Self::spin(0.1);
        let want = crate::resize_overlay::overlay_text(cols, rows);
        match controller.tab_resize_overlay_text(tab) {
            Some(text) if text == want => {}
            other => fail(format!(
                "after a resize the overlay should read {want:?}; got {other:?}"
            )),
        }

        // After the (short, 400ms configured) duration elapses, it clears.
        Self::spin(0.7);
        if let Some(text) = controller.tab_resize_overlay_text(tab) {
            fail(format!(
                "the overlay should auto-clear after its duration; still showing {text:?}"
            ));
        }

        println!(
            "OK: resize smoke — the resize overlay showed the new cols ⨯ rows grid and \
             auto-cleared after its duration."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_images_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyImagesSmoke:));
    }

    /// Image smoke: draw a Kitty image at its own size and one scaled to 4x2
    /// cells, and find both in the surface's pixels, before and after a zoom.
    /// Also checks the size reports, which use the same cell size, and that an
    /// animation plays.
    pub(super) fn run_images_smoke(&self) {
        use crate::smoke::color_bounds;
        let controller = &self.ivars().controller;
        let fail = images_fail;
        let (Some(tab), Some(surface)) =
            (controller.active_tab(), controller.active_focused_surface())
        else {
            fail("no focused surface".into());
        };

        Self::spin(0.3);
        // "/wAA" is one red RGB pixel and "AAD/" one blue one.
        let session = format!(
            "\x1b[2J\x1b[?25l\x1b[3;4H\x1b_Ga=T,f=24,s=40,v=30,i=1,q=2;{}\x1b\\\
             \x1b[8;10H\x1b_Ga=T,f=24,s=1,v=1,i=2,c=4,r=2,q=2;AAD/\x1b\\",
            "/wAA".repeat(40 * 30)
        );
        controller.feed_surface_output(tab, surface, session.as_bytes());

        let mut cells = Vec::new();
        for step in ["at startup", "after a zoom"] {
            Self::spin(0.4);
            let Some((pixels, width, cw, ch)) = controller.surface_frame(tab, surface) else {
                fail(format!("no frame {step}"));
            };
            cells.push((cw, ch));
            let (w, h) = (cw as usize, ch as usize);
            let red = color_bounds(&pixels, width, |r, g, b| r > 200 && g < 90 && b < 90);
            let blue = color_bounds(&pixels, width, |r, g, b| b > 200 && r < 90 && g < 90);
            // As (left, top, right, bottom).
            let want_red = Some((3 * w, 2 * h, 3 * w + 40, 2 * h + 30));
            let want_blue = Some((9 * w, 7 * h, 13 * w, 9 * h));
            if (red, blue) != (want_red, want_blue) {
                fail(format!(
                    "{step}, with {cw}x{ch} cells: the image at its own size is at {red:?}, \
                     expected {want_red:?}; the scaled one is at {blue:?}, expected {want_blue:?}"
                ));
            }

            controller.take_surface_reply(tab, surface);
            controller.feed_surface_output(tab, surface, b"\x1b[16t");
            let reply = controller.take_surface_reply(tab, surface);
            if reply != format!("\x1b[6;{ch};{cw}t").as_bytes() {
                fail(format!(
                    "{step}: CSI 16 t gave {reply:?} with {cw}x{ch} cells"
                ));
            }
            if cells.len() == 1 {
                controller.step_font_size(tab, FontStep::Up);
            }
        }
        if cells[0] == cells[1] {
            fail(format!("the zoom did not change the {:?} cells", cells[0]));
        }

        // An animation with a red frame and a blue one has to change color more
        // than once, with nothing but the app's own ticks to move it on.
        controller.feed_surface_output(
            tab,
            surface,
            b"\x1b[2J\x1b[H\x1b_Ga=T,f=24,s=1,v=1,i=3,c=4,r=2,q=2;/wAA\x1b\\\
              \x1b_Ga=f,i=3,f=24,s=1,v=1,z=100,q=2;AAD/\x1b\\\
              \x1b_Ga=a,i=3,r=1,z=100,s=3,q=2\x1b\\",
        );
        let mut seen: Vec<char> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seen.len() < 4 && std::time::Instant::now() < deadline {
            Self::spin(0.02);
            let Some((pixels, width, ..)) = controller.surface_frame(tab, surface) else {
                fail("no frame during the animation".into());
            };
            let red = color_bounds(&pixels, width, |r, g, b| r > 200 && g < 90 && b < 90);
            let blue = color_bounds(&pixels, width, |r, g, b| b > 200 && r < 90 && g < 90);
            let color = match (red, blue) {
                (Some(_), None) => 'r',
                (None, Some(_)) => 'b',
                _ => continue,
            };
            if seen.last() != Some(&color) {
                seen.push(color);
            }
        }
        if seen.len() < 4 {
            fail(format!("the animation only showed {seen:?}"));
        }

        println!(
            "OK: images smoke — Kitty images have the right size and place with {:?} cells, \
             and with {:?} cells after a zoom, and an animation plays.",
            cells[0], cells[1]
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_mouse2_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttyMouse2Smoke:));
    }

    /// Mouse slice-2 smoke: middle-click primary-paste + focus-follows-mouse.
    /// The harness configures `focus-follows-mouse = true` and uses a `cat`
    /// child so a paste echoes deterministically. Exits 0/1.
    pub(super) fn run_mouse2_smoke(&self) {
        use crate::context_menu::ContextAction;
        let controller = &self.ivars().controller;
        let fail = mouse2_fail;

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at mouse2 smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at mouse2 smoke start".into());
        };

        // 1. middle-click primary-paste: show a marker on screen, select it,
        //    then middle-click — which pastes the selection to the pty, so the
        //    `cat` child echoes it and the marker appears a second time. Let the
        //    login banner settle, then clear + home so the marker is at row 0
        //    (where `smoke_select_row0` selects).
        Self::spin(0.3);
        controller.feed_surface_output(tab, surface, b"\x1b[2J\x1b[HMARK123456");
        Self::spin(0.2);
        controller.smoke_select_row0(tab, surface, 10);
        let Some(selected) = controller.surface_selection_string(tab, surface) else {
            fail("failed to create a selection for the primary-paste check".into());
        };
        // Selecting with the mouse does this. It's a private pasteboard in a smoke.
        crate::clipboard::write_text(&crate::clipboard::selection_pasteboard(), &selected);
        controller.middle_click(tab, surface);
        Self::spin(0.6);
        let screen = controller
            .surface_screen_text(tab, surface)
            .unwrap_or_default();
        if screen.matches("MARK123456").count() < 2 {
            fail(format!(
                "middle-click did not primary-paste the selection (marker should appear \
                 twice).\n--- screen ---\n{screen}"
            ));
        }

        // 2. focus-follows-mouse: split right (the new pane takes focus), then
        //    simulate the mouse entering the original pane — with the config on,
        //    that focuses it (exactly what the view's `mouseEntered:` does).
        if !controller.focus_follows_mouse() {
            fail("focus-follows-mouse should be enabled by the smoke config".into());
        }
        let original = surface;
        controller.context_menu_action(tab, original, ContextAction::SplitRight);
        Self::spin(0.4);
        let new_pane = controller.active_focused_surface();
        if new_pane == Some(original) || new_pane.is_none() {
            fail("Split Right did not create + focus a new pane".into());
        }
        // The mouseEntered handler is `if focus_follows_mouse() { focus(..) }`.
        if controller.focus_follows_mouse() {
            controller.focus_surface_in_tab(tab, original);
        }
        if controller.active_focused_surface() != Some(original) {
            fail("entering the original pane with focus-follows-mouse did not focus it".into());
        }

        // 3. cmd+click on a link goes through the link check, and a plain click doesn't. The
        //    targets are recorded, so nothing opens.
        controller.set_link_recording();
        controller.feed_surface_output(
            tab,
            original,
            b"\x1b[2J\x1b[H\x1b]8;;example:target\x1b\\link\x1b]8;;\x1b\\",
        );
        let click = |super_| {
            use qwertty_term_input::mouse::{Action, Button};
            let mods = qwertty_term_input::key_mods::Mods {
                super_,
                ..Default::default()
            };
            for action in [Action::Press, Action::Release] {
                controller.mouse_to_surface(
                    tab,
                    original,
                    action,
                    Some(Button::Left),
                    mods,
                    1.0,
                    1.0,
                );
            }
        };
        click(false);
        click(true);
        let links = controller.recorded_links();
        if links != ["example:target"] {
            fail(format!(
                "cmd+click should reach the link check once; got {links:?}"
            ));
        }
        // Reloading the config turns OSC 8 links off and on.
        for (link_osc8, expected) in [(false, 1), (true, 2)] {
            controller.apply_config(&crate::config::Config {
                link_osc8,
                ..Default::default()
            });
            click(true);
            let count = controller.recorded_links().len();
            if count != expected {
                fail(format!(
                    "with link-osc8 = {link_osc8}, {count} clicks reached the link check, \
                     expected {expected}"
                ));
            }
        }

        println!(
            "OK: mouse2 smoke — middle-click primary-pasted the selection, \
             focus-follows-mouse focused the hovered pane, and cmd+click reached the link check."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_savestate_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttySaveStateSmoke:));
    }

    /// Window-save-state smoke: with `window-save-state = never` configured,
    /// assert the window is marked non-restorable and the
    /// `NSQuitAlwaysKeepsWindows` user default was set to false. Exits 0/1.
    pub(super) fn run_savestate_smoke(&self) {
        let controller = &self.ivars().controller;
        let fail = savestate_fail;

        // 1. The window reflects the config (never → non-restorable).
        match controller.active_window_is_restorable() {
            Some(false) => {}
            other => fail(format!(
                "with window-save-state=never the window should be non-restorable; got {other:?}"
            )),
        }

        // 2. The NSQuitAlwaysKeepsWindows default was set (present) and false.
        let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str("NSQuitAlwaysKeepsWindows");
        let present = defaults.objectForKey(&key).is_some();
        if !present || defaults.boolForKey(&key) {
            fail("NSQuitAlwaysKeepsWindows should be present and false for never".into());
        }

        // 3. A reload reaches the window that is open.
        controller.apply_config(&crate::config::Config {
            window_save_state: Some("always".into()),
            ..Default::default()
        });
        if controller.active_window_is_restorable() != Some(true) || !defaults.boolForKey(&key) {
            fail("reloading with always should make the open window restorable".into());
        }
        // Leave no override behind.
        controller.apply_config(&crate::config::Config::default());

        println!(
            "OK: savestate smoke — window-save-state=never marked the window non-restorable \
             and set NSQuitAlwaysKeepsWindows=false, and a reload changed both."
        );
        std::process::exit(0);
    }

    pub(super) fn schedule_session_smoke(&self) {
        self.schedule_selector(0.7, sel!(ghosttySessionSmoke:));
    }

    /// Window-session smoke (window-save-state slice 2 core): capture a live
    /// tab's tree + per-pane cwd, round-trip the JSON, capture a split, and
    /// restore a single-pane session into a fresh tab. Exits 0/1.
    pub(super) fn run_session_smoke(&self) {
        use crate::context_menu::ContextAction;
        use crate::session::{SessionAxis, SessionNode, WindowSession};
        let controller = &self.ivars().controller;
        let fail = session_fail;

        // Structural equality ignoring cwd (restored shells run `sleep`, so they
        // never emit OSC 7 — only the tree shape + ratios round-trip live).
        fn shape_eq(a: &SessionNode, b: &SessionNode) -> bool {
            match (a, b) {
                (SessionNode::Leaf { .. }, SessionNode::Leaf { .. }) => true,
                (
                    SessionNode::Split {
                        axis: aax,
                        ratio: ar,
                        first: af,
                        second: asec,
                    },
                    SessionNode::Split {
                        axis: bax,
                        ratio: br,
                        first: bf,
                        second: bsec,
                    },
                ) => {
                    aax == bax && (ar - br).abs() < 0.02 && shape_eq(af, bf) && shape_eq(asec, bsec)
                }
                _ => false,
            }
        }

        let Some(tab) = controller.active_tab() else {
            fail("no active tab at session smoke start".into());
        };
        let Some(surface) = controller.active_focused_surface() else {
            fail("no focused surface at session smoke start".into());
        };

        // 0. OS restoration wiring: with the default config the window is
        //    restorable and carries the restoration identifier the app delegate's
        //    restorationClass matches on relaunch.
        if controller.active_window_is_restorable() != Some(true) {
            fail("default-config window should be restorable".into());
        }
        match controller.active_window_identifier().as_deref() {
            Some(WINDOW_RESTORATION_IDENTIFIER) => {}
            other => fail(format!(
                "restorable window should carry the restoration identifier; got {other:?}"
            )),
        }

        // 1. Set a cwd via OSC 7, then capture — the single leaf carries it.
        controller.feed_surface_output(tab, surface, b"\x1b]7;file:///tmp\x07");
        Self::spin(0.2);
        let Some(captured) = controller.capture_window_session(tab) else {
            fail("capture_window_session returned None".into());
        };
        match &captured.tree {
            SessionNode::Leaf { cwd } if cwd.as_deref() == Some("/tmp") => {}
            other => fail(format!("captured leaf cwd should be /tmp; got {other:?}")),
        }

        // 2. JSON round-trips.
        let json = captured.to_json();
        match WindowSession::from_json(&json) {
            Some(back) if back == captured => {}
            other => fail(format!("session JSON did not round-trip; got {other:?}")),
        }

        // 3. A split is captured as a two-leaf tree.
        controller.context_menu_action(tab, surface, ContextAction::SplitRight);
        Self::spin(0.3);
        let Some(split_session) = controller.capture_window_session(tab) else {
            fail("capture after split returned None".into());
        };
        if split_session.tree.leaf_count() != 2 {
            fail(format!(
                "a split should capture two leaves; got {}",
                split_session.tree.leaf_count()
            ));
        }

        // 4. Restore a single-pane session → a fresh, distinct tab is spawned.
        let single = WindowSession::new(SessionNode::Leaf {
            cwd: Some("/tmp".into()),
        });
        let before = controller.tab_count();
        let Some(new_tab) = controller.restore_window_session(&single) else {
            fail("restore_window_session returned None".into());
        };
        Self::spin(0.3);
        if new_tab == tab || controller.tab_count() != before + 1 {
            fail("restore did not spawn a distinct new tab".into());
        }

        // 5. Restore a multi-pane session (0 | (1 / 2) with non-even ratios) and
        //    re-capture the rebuilt tab: the structure + ratios must match.
        let multi = WindowSession::new(SessionNode::Split {
            axis: SessionAxis::Horizontal,
            ratio: 0.7,
            first: Box::new(SessionNode::Leaf { cwd: None }),
            second: Box::new(SessionNode::Split {
                axis: SessionAxis::Vertical,
                ratio: 0.3,
                first: Box::new(SessionNode::Leaf { cwd: None }),
                second: Box::new(SessionNode::Leaf { cwd: None }),
            }),
        });
        let Some(rebuilt_tab) = controller.restore_window_session(&multi) else {
            fail("restore of a multi-pane session returned None".into());
        };
        Self::spin(0.5);
        let Some(rebuilt) = controller.capture_window_session(rebuilt_tab) else {
            fail("capture of the rebuilt tab returned None".into());
        };
        if rebuilt.tree.leaf_count() != 3 {
            fail(format!(
                "rebuilt tree should have three panes; got {}",
                rebuilt.tree.leaf_count()
            ));
        }
        if !shape_eq(&rebuilt.tree, &multi.tree) {
            fail(format!(
                "rebuilt tree shape/ratios did not match the session; got {:?}",
                rebuilt.tree
            ));
        }

        // 6. Persist `tab`'s live session through a real `NSKeyedArchiver` and
        //    recover it from an `NSKeyedUnarchiver` — the exact Cocoa coder path
        //    macOS drives for window-restoration state. Proves the NSCoder codec
        //    (`encode_session_into` / `decode_session_from`) round-trips.
        use objc2::AllocAnyThread;
        use objc2_foundation::{NSKeyedArchiver, NSKeyedUnarchiver};
        let live = controller
            .capture_window_session(tab)
            .unwrap_or_else(|| fail("capture of the coder-source tab returned None".into()));
        let archiver = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
        controller.encode_session_into(&archiver, tab);
        archiver.finishEncoding();
        let data = archiver.encodedData();
        let unarchiver = match unsafe {
            NSKeyedUnarchiver::initForReadingFromData_error(NSKeyedUnarchiver::alloc(), &data)
        } {
            Ok(u) => u,
            Err(e) => fail(format!("NSKeyedUnarchiver init failed: {e:?}")),
        };
        let Some(decoded) = Controller::decode_session_from(&unarchiver) else {
            fail("decode_session_from recovered no session from the archive".into());
        };
        if decoded != live {
            fail(format!(
                "coder round-trip changed the session; encoded {live:?}, decoded {decoded:?}"
            ));
        }

        println!(
            "OK: session smoke — captured a tab's tree + cwd, round-tripped the JSON, \
             captured a split as two leaves, restored a single-pane session into a fresh \
             tab, rebuilt a 3-pane session (structure + ratios) into another, and \
             round-tripped a live session through a real NSKeyedArchiver/NSCoder."
        );
        std::process::exit(0);
    }

    /// Pump the run loop for `secs` so scheduled io + pace ticks make progress
    /// (the smoke drives assertions synchronously between focus switches, but the
    /// pty round-trip + render happen on the run loop). Runs the default run loop
    /// in short slices.
    fn spin(secs: f64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
        while std::time::Instant::now() < deadline {
            let rl = objc2_foundation::NSRunLoop::currentRunLoop();
            let until = objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.02);
            rl.runUntilDate(&until);
        }
    }

    /// Schedule a one-shot `selector` on `self` `secs` out.
    pub(super) fn schedule_selector(&self, secs: f64, selector: Sel) {
        let target: &AnyObject = self.as_ref();
        // SAFETY: the delegate outlives the timer; the selector is implemented
        // on this class; main-thread call.
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                secs,
                target,
                selector,
                None,
                false,
            );
        }
    }

    /// Schedule a one-shot auto-exit `ms` milliseconds out (smoke mode).
    pub(super) fn schedule_auto_exit(&self, ms: u64) {
        let interval = ms as f64 / 1000.0;
        let target: &AnyObject = self.as_ref();
        // SAFETY: as above; one-shot (repeats = false).
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                target,
                sel!(ghosttyAutoExit:),
                None,
                false,
            );
        }
    }
}

/// Print a splits smoke failure and exit non-zero.
fn splits_fail(msg: String) -> ! {
    eprintln!("FAIL: splits smoke — {msg}");
    std::process::exit(1);
}

/// Print a focus smoke failure and exit non-zero.
fn focus_fail(msg: String) -> ! {
    eprintln!("FAIL: focus smoke — {msg}");
    std::process::exit(1);
}

/// Print a search smoke failure and exit non-zero.
fn search_fail(msg: String) -> ! {
    eprintln!("FAIL: search smoke — {msg}");
    std::process::exit(1);
}

/// Print a selection-smoke failure and exit non-zero. Free `!`-returning fn so
/// it works inside `Option::unwrap_or_else` closures (which need the never
/// type).
fn selection_fail(msg: String) -> ! {
    eprintln!("FAIL: selection smoke — {msg}");
    std::process::exit(1);
}

/// Print a title-smoke failure and exit non-zero.
fn title_fail(msg: String) -> ! {
    eprintln!("FAIL: title smoke — {msg}");
    std::process::exit(1);
}

/// Print a quick-terminal-smoke failure and exit non-zero.
fn quickterm_fail(msg: String) -> ! {
    eprintln!("FAIL: quick-terminal smoke — {msg}");
    std::process::exit(1);
}

/// Print a bell-smoke failure and exit non-zero.
fn bell_fail(msg: String) -> ! {
    eprintln!("FAIL: bell smoke — {msg}");
    std::process::exit(1);
}

/// Print a mouse-smoke failure and exit non-zero.
/// Control-surface text captured before the tmux session is torn down, so the
/// lifecycle smoke can tell "the shell repainted" from "the window is frozen".
static CONTROL_TEXT_BEFORE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Print a tmux-lifecycle-smoke failure and exit non-zero.
fn tmuxlife_fail(msg: String) -> ! {
    eprintln!("FAIL: tmux lifecycle smoke — {msg}");
    std::process::exit(1);
}

fn mouse_fail(msg: String) -> ! {
    eprintln!("FAIL: mouse smoke — {msg}");
    std::process::exit(1);
}

/// Print a clipboard-smoke failure and exit non-zero.
fn clipboard_fail(msg: String) -> ! {
    eprintln!("FAIL: clipboard smoke — {msg}");
    std::process::exit(1);
}

/// Print a window-state smoke failure and exit non-zero.
fn windowstate_fail(msg: String) -> ! {
    eprintln!("FAIL: window-state smoke — {msg}");
    std::process::exit(1);
}

/// Print a notify-smoke failure and exit non-zero.
fn notify_fail(msg: String) -> ! {
    eprintln!("FAIL: notify smoke — {msg}");
    std::process::exit(1);
}

/// Print a command-finish smoke failure and exit non-zero.
fn notifycmd_fail(msg: String) -> ! {
    eprintln!("FAIL: notifycmd smoke — {msg}");
    std::process::exit(1);
}

/// Print a progress-bar smoke failure and exit non-zero.
fn progress_fail(msg: String) -> ! {
    eprintln!("FAIL: progress smoke — {msg}");
    std::process::exit(1);
}

/// Print a confirm-close smoke failure and exit non-zero.
fn confirmclose_fail(msg: String) -> ! {
    eprintln!("FAIL: confirm-close smoke — {msg}");
    std::process::exit(1);
}

/// Print a resize-overlay smoke failure and exit non-zero.
fn resize_fail(msg: String) -> ! {
    eprintln!("FAIL: resize smoke — {msg}");
    std::process::exit(1);
}

/// Print an image smoke failure and exit non-zero.
fn images_fail(msg: String) -> ! {
    eprintln!("FAIL: images smoke — {msg}");
    std::process::exit(1);
}

/// Print a mouse-2 smoke failure and exit non-zero.
fn mouse2_fail(msg: String) -> ! {
    eprintln!("FAIL: mouse2 smoke — {msg}");
    std::process::exit(1);
}

/// Print a save-state smoke failure and exit non-zero.
fn savestate_fail(msg: String) -> ! {
    eprintln!("FAIL: savestate smoke — {msg}");
    std::process::exit(1);
}

/// Print a session smoke failure and exit non-zero.
fn session_fail(msg: String) -> ! {
    eprintln!("FAIL: session smoke — {msg}");
    std::process::exit(1);
}

/// Print a wordchars smoke failure and exit non-zero.
fn wordchars_fail(msg: String) -> ! {
    eprintln!("FAIL: wordchars smoke — {msg}");
    std::process::exit(1);
}

/// Print a mouse-shift smoke failure and exit non-zero.
fn mouseshift_fail(msg: String) -> ! {
    eprintln!("FAIL: mouse-shift smoke — {msg}");
    std::process::exit(1);
}

/// Print a clear-copy smoke failure and exit non-zero.
fn clearcopy_fail(msg: String) -> ! {
    eprintln!("FAIL: clear-copy smoke — {msg}");
    std::process::exit(1);
}

/// Print a window-chrome smoke failure and exit non-zero.
fn windowchrome_fail(msg: String) -> ! {
    eprintln!("FAIL: window-chrome smoke — {msg}");
    std::process::exit(1);
}

/// Print a tab-keys smoke failure and exit non-zero. Free `!`-returning fn so it
/// works inside `Option::unwrap_or_else` closures (which need the never type).
fn tabkeys_fail(msg: String) -> ! {
    eprintln!("FAIL: tab-keys smoke — {msg}");
    std::process::exit(1);
}

// macOS physical (Carbon `kVK_*`) keycodes used by the tab-keys smoke's
// synthetic events. Layout-independent, matching `crate::input::keymap`.
const KEYCODE_TAB: u16 = 0x30; // kVK_Tab
const KEYCODE_RETURN: u16 = 0x24; // kVK_Return
const KEYCODE_F: u16 = 0x03; // kVK_ANSI_F
const KEYCODE_V: u16 = 0x09; // kVK_ANSI_V
const KEYCODE_ESCAPE: u16 = 0x35; // kVK_Escape
const KEYCODE_I: u16 = 0x22; // kVK_ANSI_I
const KEYCODE_1: u16 = 0x12; // kVK_ANSI_1
const KEYCODE_3: u16 = 0x14; // kVK_ANSI_3
const KEYCODE_5: u16 = 0x17; // kVK_ANSI_5
const KEYCODE_9: u16 = 0x19; // kVK_ANSI_9

// Modifier-flag combos for the tab-keys smoke's synthetic events.
const TAB_MOD_NONE: NSEventModifierFlags = NSEventModifierFlags::empty();
const TAB_MOD_SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
const TAB_MOD_CTRL: NSEventModifierFlags = NSEventModifierFlags::Control;
const TAB_MOD_CMD: NSEventModifierFlags = NSEventModifierFlags::Command;

const TAB_MOD_CTRL_SHIFT: NSEventModifierFlags =
    NSEventModifierFlags(NSEventModifierFlags::Control.0 | NSEventModifierFlags::Shift.0);

/// Encode a Tab keypress (optionally Shift-modified) through the *pure* encoder
/// with default (non-kitty) options — the exact path the view's `keyDown:` uses
/// for a tab that is not a built-in chord. Used by the tab-keys smoke's
/// pty-encoding regression: plain Tab → `\t`, Shift+Tab → CSI Z.
fn encode_tab_key(shift: bool) -> Vec<u8> {
    let raw = RawKeyEvent {
        keycode: KEYCODE_TAB,
        shift,
        text: if shift {
            String::new()
        } else {
            "\t".to_string()
        },
        ..Default::default()
    };
    crate::input::translate::encode_raw(
        &raw,
        &InputConfig::default(),
        qwertty_term_input::key_encode::Options::default(),
    )
}

/// Map a script character to a synthetic `(macOS keyCode, characters-string)`
/// pair for building a `keyDown` `NSEvent`. Only the characters used by the
/// smoke script (`echo <marker>\n`) need real keycodes; everything else falls
/// back to keycode 0 with its literal character, which the `NSTextInputClient`
/// `insertText` path still delivers verbatim (the keycode only matters for
/// keys that encode as control sequences, e.g. Enter). Newline maps to Return.
fn synth_key_for_char(ch: char) -> (u16, String) {
    match ch {
        '\n' | '\r' => (0x24, "\r".to_string()), // Return
        ' ' => (0x31, " ".to_string()),          // Space
        // Letters/digits/punctuation: keycode is irrelevant to the insertText
        // path; use 0 and carry the literal character.
        other => (0, other.to_string()),
    }
}

/// The substring the type-smoke asserts on: the argument of the scripted
/// `echo <marker>` (everything after the first space, trimmed of the trailing
/// newline). For a non-echo script, falls back to the whole trimmed script.
fn smoke_marker(script: &str) -> String {
    let trimmed = script.trim_end_matches(['\n', '\r']);
    trimmed
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}
