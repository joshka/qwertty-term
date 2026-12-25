//! Selection, search and scrolling in a pane.

use super::*;

impl Surface {
    /// Convert a device-pixel viewport position into a `(col, row)` cell.
    pub(super) fn cell_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        geometry::cell_at(
            x,
            y,
            self.cols,
            self.rows,
            self.font.cell_width,
            self.font.cell_height,
        )
    }

    // -- selection gestures ------------------------------------------------

    /// Like [`Surface::cell_at`] but with the position clamped into the grid
    /// first — drags routinely leave the pane (that's what edge-autoscroll is
    /// for), and upstream clamps too (`posToViewport`).
    pub(super) fn cell_at_clamped(&self, x: f32, y: f32) -> (usize, usize) {
        let max_x = (self.cols * self.font.cell_width as usize).saturating_sub(1) as f32;
        let max_y = (self.rows * self.font.cell_height as usize).saturating_sub(1) as f32;
        let cx = x.clamp(0.0, max_x.max(0.0));
        let cy = y.clamp(0.0, max_y.max(0.0));
        self.cell_at(cx, cy).unwrap_or((0, 0))
    }

    /// The absolute screen point under device-pixel `(x, y)` at this pane's
    /// current scrollback offset, or `None` outside the grid / on an
    /// unwritten pad row.
    fn screen_point_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let cell = self.cell_at(x, y)?;
        self.engine()
            .window_to_screen_point(cell.0, cell.1, self.scrollback_offset)
    }

    /// The [`crate::gesture::Geometry`] for this pane's current grid.
    fn gesture_geometry(&self) -> crate::gesture::Geometry {
        crate::gesture::Geometry {
            columns: self.cols as u32,
            cell_width: self.font.cell_width,
            padding_left: 0,
            screen_height: (self.rows * self.font.cell_height as usize) as u32,
        }
    }

    /// Handle a left-button press for selection: shift-click extends an
    /// existing selection (upstream `Surface.zig:3785-3820`); otherwise the
    /// gesture counts the click and returns the standard single/double/triple
    /// selection, which is applied here (single click with an existing
    /// selection clears it — `Surface.zig:4014-4022`).
    pub(super) fn selection_press(
        &mut self,
        mods: qwertty_term_input::key_mods::Mods,
        x: f32,
        y: f32,
        interval: std::time::Duration,
    ) {
        let now = std::time::Instant::now();
        let alt_screen = self.engine().alt_screen_active();

        // Shift-click continues the previous gesture instead of starting a
        // new click sequence — but only when a selection exists and we are
        // outside the click-repeat interval (a quick shift-click may be
        // increasing the click count instead).
        if mods.shift && self.gesture.click_count() > 0 {
            let has_selection = self.engine().selection().is_some();
            let within_interval = self
                .gesture
                .click_time()
                .is_some_and(|t| now.duration_since(t) <= interval);
            if has_selection && !within_interval {
                self.selection_drag(x, y, mods.alt);
                return;
            }
        }

        let Some(point) = self.screen_point_at(x, y) else {
            return;
        };
        // Upstream behaviors: [cell, word, ctrl-or-super ? output : line]
        // (`Surface.zig:3977-3981`).
        let behaviors = [
            crate::gesture::Behavior::Cell,
            crate::gesture::Behavior::Word,
            if mods.ctrl || mods.super_ {
                crate::gesture::Behavior::Output
            } else {
                crate::gesture::Behavior::Line
            },
        ];
        let press = crate::gesture::Press {
            time: now,
            point,
            xpos: x as f64,
            ypos: y as f64,
            // Repeat distance: one cell width (`Surface.zig:3974`).
            max_distance: self.font.cell_width as f64,
            repeat_interval: interval,
            alt_screen,
            behaviors,
            boundary_codepoints: &self.word_boundaries,
        };
        // The gesture needs the engine during the press (word/line lookup);
        // take it out so the engine guard's `&self` borrow and the gesture's
        // `&mut` don't overlap.
        let mut gesture = std::mem::take(&mut self.gesture);
        let sel = {
            let engine = self.engine();
            gesture.press(&engine, &press)
        };
        self.gesture = gesture;

        match sel {
            // Press selections (word/line/output) are never rectangular.
            Some((a, b)) => {
                self.engine().select_screen_points(a, b, false);
            }
            None => {
                // A fresh single click clears any existing selection.
                if self.gesture.click_count() == 1 && self.engine().selection().is_some() {
                    self.engine().clear_selection();
                }
            }
        }
    }

    /// Handle a left-button drag for selection at the gesture's granularity.
    /// `rectangle` is whether option is held (macOS rectangle-select state,
    /// upstream `surface_mouse.zig:121-126`). A `None` drag selection clears
    /// (upstream `cursorPosCallback` applies the drag result verbatim).
    pub(super) fn selection_drag(&mut self, x: f32, y: f32, rectangle: bool) {
        if self.gesture.click_count() == 0 {
            return;
        }
        let alt_screen = self.engine().alt_screen_active();
        if !self.gesture.anchor_valid(alt_screen) {
            return;
        }
        let cell = self.cell_at_clamped(x, y);
        let Some(point) =
            self.engine()
                .window_to_screen_point(cell.0, cell.1, self.scrollback_offset)
        else {
            return;
        };
        let drag = crate::gesture::Drag {
            point,
            xpos: x as f64,
            ypos: y as f64,
            rectangle,
            alt_screen,
            geometry: self.gesture_geometry(),
            boundary_codepoints: &self.word_boundaries,
        };
        let mut gesture = std::mem::take(&mut self.gesture);
        let sel = {
            let engine = self.engine();
            gesture.drag(&engine, &drag)
        };
        self.gesture = gesture;

        match sel {
            Some((a, b)) => {
                // Only cell-granular drags honor the rectangle flag (word/
                // line/output selections are always linear upstream).
                let rect = rectangle && self.gesture.behavior() == crate::gesture::Behavior::Cell;
                self.engine().select_screen_points(a, b, rect);
            }
            None => {
                self.engine().clear_selection();
            }
        }
    }

    /// Handle a left-button release: end the drag phase (keeping the click
    /// count so the next press can double/triple), and copy the
    /// selection as `copy-on-select` says, if there is one (upstream copies on
    /// release only — `Surface.zig:3860-3872`).
    pub(super) fn selection_release(&mut self, x: f32, y: f32, copy: SelectionCopy) {
        let alt_screen = self.engine().alt_screen_active();
        let point = self.screen_point_at(x, y);
        self.gesture.release(point, alt_screen);
        copy.copy(|trim| self.engine().selection_string_opt(trim));
    }

    /// One selection-autoscroll tick: while a drag is parked past the top or
    /// bottom edge with the button held, scroll the viewport one row in that
    /// direction and continue the drag at the parked pointer position (the
    /// row now under it). Driven by the ~60Hz pace tick, mirroring upstream's
    /// ~15ms `selection_scroll` io timer (`SelectionGesture.autoscrollTick`).
    pub(super) fn selection_autoscroll_tick(&mut self) {
        if !self
            .held_buttons
            .contains(qwertty_term_input::mouse::Button::Left)
            || self.is_dead()
        {
            return;
        }
        let Some((xpos, ypos, rectangle)) = self.gesture.last_drag() else {
            return;
        };
        match self.gesture.autoscroll() {
            crate::gesture::Autoscroll::None => return,
            crate::gesture::Autoscroll::Up => {
                let max = self.engine().scrollback_len();
                self.scrollback_offset = (self.scrollback_offset + 1).min(max);
            }
            crate::gesture::Autoscroll::Down => {
                self.scrollback_offset = self.scrollback_offset.saturating_sub(1);
            }
        }
        self.selection_drag(xpos as f32, ypos as f32, rectangle);
    }

    /// Snap this pane's viewport back to the live active area (offset 0) and
    /// clear the wheel accumulator. Called on key input to this pane (upstream
    /// `scroll-to-bottom.keystroke`, default on).
    pub(super) fn snap_to_bottom(&mut self) {
        self.scrollback_offset = 0;
        self.wheel = crate::scroll::WheelState::default();
    }

    // -- search ----------------------------------------------------------

    /// The pane view's bounds in points (for overlay placement).
    fn view_bounds(&self) -> NSRect {
        self.view.bounds()
    }

    /// Open the search bar on this pane: create the overlay lazily (parented to
    /// this pane's view), show it, focus its field, and mark the search state
    /// active. Idempotent — re-opening just re-focuses the existing overlay.
    fn search_open(
        &mut self,
        mtm: MainThreadMarker,
        controller: Controller,
        tab: TabId,
        surface: SurfaceId,
    ) {
        self.search.open();
        self.search_highlight_dirty.set(true);
        let bounds = self.view_bounds();
        if self.search_overlay.is_none() {
            let overlay =
                crate::search_overlay::SearchOverlay::new(mtm, controller, tab, surface, bounds);
            self.view.addSubview(&overlay);
            self.search_overlay = Some(overlay);
        }
        if let Some(overlay) = &self.search_overlay {
            overlay.open(bounds);
            overlay.set_counter(&self.search.counter_label());
        }
    }

    /// Close the search bar: hide the overlay (returning focus to the terminal),
    /// clear the match state, and snap back to the live viewport.
    pub(super) fn search_close(&mut self) {
        if let Some(overlay) = &self.search_overlay {
            overlay.close();
        }
        self.search.close();
        self.engine().search_start(b"");
        // Repaint to drop the now-cleared match highlights.
        self.search_highlight_dirty.set(true);
        // Returning to the live view after a scrolled-to match is the least
        // surprising default (matches scroll-to-bottom on keystroke).
        self.scrollback_offset = 0;
    }

    /// Search for a new needle. This starts the search, and [`Self::search_step`] goes on with it
    /// in every tick. A no-op if the search bar is not open.
    pub(super) fn search_set_needle(&mut self, needle: &str) {
        if !self.search.is_active() {
            return;
        }
        self.engine().search_start(needle.as_bytes());
        self.search.start(needle);
        // The new needle can have as many matches as the last one.
        self.search_highlight_dirty.set(true);
        self.update_search_counter();
        self.search_step();
    }

    /// Search on for a short time, and look at new output.
    pub(super) fn search_step(&mut self) {
        if !self.search.is_searching() || self.is_dead() {
            return;
        }
        let progress = self.engine().search_step(crate::search::STEP);
        let label = self.search.counter_label();
        if self.search.set_progress(progress) {
            self.search_navigate(true);
        } else if self.search.counter_label() != label {
            self.update_search_counter();
        }
    }

    fn update_search_counter(&self) {
        if let Some(overlay) = &self.search_overlay {
            overlay.set_counter(&self.search.counter_label());
        }
    }

    /// Move to the next (`forward`) or previous match, scroll it into view, and
    /// update the counter. A no-op if search is closed or there are no matches.
    fn search_navigate(&mut self, forward: bool) {
        if !self.search.is_searching() {
            return;
        }
        let (range, progress) = {
            let mut engine = self.engine();
            let range = engine.search_select(forward);
            (range, engine.search_step(std::time::Duration::ZERO))
        };
        self.search.set_progress(progress);
        // The current-match tint moved; force a repaint (a same-viewport step,
        // e.g. two matches on one screen, wouldn't otherwise redraw).
        self.search_highlight_dirty.set(true);
        if let Some(range) = range {
            self.scroll_match_into_view(range);
        }
        self.update_search_counter();
    }

    /// Set this pane's scrollback offset so `range`'s top row sits at the top of
    /// the viewport (clamped to the live-area/top-of-history bounds). Reuses the
    /// same `scrollback_offset` machinery wheel-scroll drives.
    ///
    /// The snapshot maps `window_top = total_rows - (offset + rows)`, i.e.
    /// `window_top = scrollback_len - offset`; to put absolute row `R` at the
    /// top we need `offset = scrollback_len - R`, clamped to `[0,
    /// scrollback_len]`.
    fn scroll_match_into_view(&mut self, range: crate::selection::ScreenRange) {
        let scrollback_len = self.engine().scrollback_len();
        let row = range.top_left.1;
        let offset = scrollback_len.saturating_sub(row);
        self.scrollback_offset = offset.min(scrollback_len);
    }

    /// Move this pane's scrollback viewport per a keybind scroll action
    /// (`scroll_page_up`/`scroll_to_top`/…). Uses the same `scrollback_offset`
    /// the wheel path drives, so the next rendered frame reflects the move.
    fn scroll_viewport(&mut self, to: crate::scroll::ScrollTo) {
        let max = self.engine().scrollback_len();
        let page = self.rows.max(1);
        self.scrollback_offset =
            crate::scroll::scrolled_offset(to, self.scrollback_offset, max, page);
    }

    /// Whether this pane's search bar is currently open (smoke/test).
    pub(super) fn search_is_active(&self) -> bool {
        self.search.is_active()
    }

    /// This pane's current match count (smoke/test).
    pub(super) fn search_match_count(&self) -> usize {
        self.search.count()
    }

    /// This pane's current (navigated-to) match index, 0-based (smoke/test).
    pub(super) fn search_current_index(&self) -> Option<usize> {
        self.search.current_index()
    }

    /// This pane's current search needle (smoke/test).
    pub(super) fn search_needle(&self) -> String {
        self.search.needle().to_string()
    }

    /// Smoke/test: a retained handle to this pane's search overlay, if created.
    /// Cloned out so the caller can drop the controller borrow before firing a
    /// button (whose action re-enters the controller).
    pub(super) fn search_overlay_cloned(
        &self,
    ) -> Option<Retained<crate::search_overlay::SearchOverlay>> {
        self.search_overlay.clone()
    }

    /// Apply one wheel event to this pane: run the decision ladder over the
    /// live mode state and either report (buttons 4/5), emit alternate-scroll
    /// cursor keys, or move the scrollback viewport. Port of the body of
    /// upstream `scrollCallback` (Surface.zig 3437–3599).
    ///
    /// `yoff` is the raw vertical scroll (macOS `scrollingDeltaY`; positive =
    /// up), `precision` whether it is a precision (trackpad) delta, `mods` the
    /// live modifiers (for the reporting path). `mult` is the configured
    /// multiplier.
    pub(super) fn apply_wheel(
        &mut self,
        yoff: f64,
        precision: bool,
        mods: qwertty_term_input::key_mods::Mods,
        mult: crate::scroll::ScrollMultiplier,
        display_max: Option<usize>,
    ) {
        let cell_h = self.font.cell_height as f64;
        let delta = self.wheel.row_delta(yoff, precision, cell_h, mult);
        if delta == 0 {
            return;
        }

        // Display-only tmux pane: no pty, no live mode state of its own — just
        // move the scrollback viewport, clamped to the Viewer pane terminal's
        // real history length. Reporting / alt-scroll / cursor-key paths need a
        // pty and are slice-5d (mouse routing to panes); a pane in alt-screen
        // has 0 scrollback, so this naturally no-ops there.
        if let Some(max) = display_max {
            if let crate::scroll::WheelOutcome::Viewport { rows_up } =
                crate::scroll::decide(delta, false, false, false)
            {
                let cur = self.scrollback_offset as isize;
                self.scrollback_offset = (cur + rows_up).clamp(0, max as isize) as usize;
            }
            return;
        }

        let (reporting_active, alt_screen, alt_scroll, cursor_keys) = {
            let engine = self.engine();
            (
                engine.mouse_event() != qwertty_term_input::mouse_encode::MouseEvent::None,
                engine.alt_screen_active(),
                engine.mouse_alternate_scroll(),
                engine.key_encode_options().cursor_key_application,
            )
        };

        match crate::scroll::decide(delta, reporting_active, alt_screen, alt_scroll) {
            crate::scroll::WheelOutcome::None => {}
            crate::scroll::WheelOutcome::AltScrollKeys { count, up } => {
                // Upstream clears the selection before sending cursor keys.
                self.engine().clear_selection();
                self.gesture.reset();
                let bytes = arrow_key_bytes(up, cursor_keys);
                for _ in 0..count {
                    self.send_pty(&bytes);
                }
            }
            crate::scroll::WheelOutcome::Report { count, up } => {
                // Upstream clears the selection when reporting is active
                // (a shift-override selection could exist).
                self.engine().clear_selection();
                self.gesture.reset();
                for _ in 0..count {
                    self.report_wheel(up, mods);
                }
            }
            crate::scroll::WheelOutcome::Viewport { rows_up } => {
                // Positive `rows_up` scrolls *up* into history (increases the
                // offset); negative scrolls back down toward the active area.
                let max = self.engine().scrollback_len();
                let cur = self.scrollback_offset as isize;
                let next = (cur + rows_up).clamp(0, max as isize);
                self.scrollback_offset = next as usize;
            }
        }
    }

    /// Emit one xterm wheel button-4 (up) / button-5 (down) press report,
    /// re-using the existing mouse encode path so the bytes are byte-identical
    /// to a direct wheel report. A no-op if reporting produced nothing.
    pub(super) fn report_wheel(&mut self, up: bool, mods: qwertty_term_input::key_mods::Mods) {
        use qwertty_term_input::mouse::{Action, Button};
        let button = if up { Button::Four } else { Button::Five };
        let (event_mode, format) = {
            let engine = self.engine();
            (engine.mouse_event(), engine.mouse_format())
        };
        let ctx = crate::input::mouse::MouseContext {
            event_mode,
            format,
            screen_width: (self.cols * self.font.cell_width as usize) as f64,
            screen_height: (self.rows * self.font.cell_height as usize) as f64,
            cell_width: self.font.cell_width as f64,
            cell_height: self.font.cell_height as f64,
            any_button_pressed: self.held_buttons.any(),
        };
        // The wheel is a button that is pressed where the mouse is.
        let (x, y) = self.pointer.unwrap_or_default();
        let bytes = crate::input::mouse::encode(
            Action::Press,
            Some(button),
            mods,
            x,
            y,
            &ctx,
            &mut self.last_mouse_cell,
        );
        if !bytes.is_empty() {
            self.send_pty(&bytes);
        }
    }
}

/// The byte sequence for a synthetic cursor-up/down arrow key on the
/// alternate-scroll path, respecting DECCKM (`cursor_keys` application mode).
/// Matches upstream `scrollCallback`: application mode `ESC O A`/`ESC O B`,
/// normal mode `ESC [ A`/`ESC [ B`.
pub(super) fn arrow_key_bytes(up: bool, cursor_key_application: bool) -> Vec<u8> {
    match (up, cursor_key_application) {
        (true, true) => b"\x1bOA".to_vec(),
        (false, true) => b"\x1bOB".to_vec(),
        (true, false) => b"\x1b[A".to_vec(),
        (false, false) => b"\x1b[B".to_vec(),
    }
}

impl Controller {
    // -- search dispatch -------------------------------------------------

    /// Open (toggle-on) the search bar on the focused pane of `tab`. If it is
    /// already open, re-focus it (a second Cmd+F is a no-op-ish re-focus, not a
    /// close — matching upstream where `end_search` is a separate binding).
    pub fn search_start(&self, tab: TabId) {
        let mtm = self.0.borrow().mtm;
        let controller = self.clone();
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        let surface_id = t.tree.focused();
        if let Some(s) = t.surfaces.get_mut(&surface_id) {
            s.search_open(mtm, controller, tab, surface_id);
        }
    }

    /// Close the search bar on `surface` in `tab` (Escape / Cmd+Shift+F).
    pub fn search_end(&self, tab: TabId, surface: SurfaceId) {
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.search_close();
        }
    }

    /// The needle changed in `surface`'s search field (`tab`): re-run the
    /// incremental search and update highlights + counter + scroll.
    pub fn search_set_needle(&self, tab: TabId, surface: SurfaceId, needle: &str) {
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.search_set_needle(needle);
        }
    }

    /// Navigate to the next match in `surface`'s search (`tab`).
    pub fn search_navigate_next(&self, tab: TabId, surface: SurfaceId) {
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.search_navigate(true);
        }
    }

    /// Navigate to the previous match in `surface`'s search (`tab`).
    pub fn search_navigate_previous(&self, tab: TabId, surface: SurfaceId) {
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.search_navigate(false);
        }
    }

    /// Dispatch a resolved [`SearchAction`](crate::searchkeys::SearchAction)
    /// from a key chord to the focused pane of `tab`. `Start`/`End` target the
    /// focused pane; `Next`/`Previous` target it too. Called from the view's
    /// `performKeyEquivalent:`.
    pub fn handle_search_action(&self, tab: TabId, action: crate::searchkeys::SearchAction) {
        use crate::searchkeys::SearchAction;
        let surface = {
            let state = self.0.borrow();
            state.tabs.get(&tab).map(|t| t.tree.focused())
        };
        let Some(surface) = surface else { return };
        match action {
            SearchAction::Start => self.search_start(tab),
            SearchAction::End => self.search_end(tab, surface),
            SearchAction::Next => self.search_navigate_next(tab, surface),
            SearchAction::Previous => self.search_navigate_previous(tab, surface),
        }
    }

    /// Move the focused pane's scrollback viewport per a keybind scroll action
    /// (`scroll_page_up`/`scroll_to_bottom`/…).
    pub(super) fn scroll_focused_surface(&self, tab: TabId, to: crate::scroll::ScrollTo) {
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        let sid = t.tree.focused();
        if let Some(s) = t.surfaces.get_mut(&sid) {
            s.scroll_viewport(to);
        }
    }
}
