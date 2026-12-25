//! Keys, shortcuts and the mouse.

use super::*;

impl Controller {
    /// Execute a built-in tab-navigation action against the active window's
    /// native tab group. Returns whether it did anything (a live tab existed).
    ///
    /// Runtime semantics are ported from upstream `onGotoTab`
    /// (`macos/Sources/Features/Terminal/TerminalController.swift` ~1500–1546):
    /// next/previous **wrap** (cyclic), `GotoTab(N)` is 1-based and **clamps**
    /// to the last tab (`min(N-1, count-1)`), `LastTab` selects the last tab.
    ///
    /// Ordering follows the native `tabGroup.windows` order (what the user sees
    /// in the tab bar), not our registry's insertion order — they can differ
    /// once tabs are reordered by drag. We select the target window with
    /// `makeKeyAndOrderFront`, exactly as upstream does; that fires
    /// `windowDidBecomeKey:` on the target's [`WindowDelegate`], which calls
    /// [`Controller::set_active`], so the registry's active pointer resyncs
    /// through the same path a manual tab-bar click uses (no separate
    /// bookkeeping to drift).
    /// Resolve a chord (physical key + mods) against the keybind [`Set`] and, if
    /// it maps to a tab/split/search action this seam handles, perform it.
    /// Returns `true` if the chord was consumed. This is the unified replacement
    /// for the bespoke `tabkeys`/`splitkeys`/`searchkeys` resolve tables: the
    /// lookup is the ported `Set` (`default_set()` + user config), the dispatch
    /// is [`Self::perform_keybind_chord`]. Called from `performKeyEquivalent:`.
    pub fn handle_keybind_chord(
        &self,
        tab: TabId,
        surface: SurfaceId,
        key: qwertty_term_input::key::Key,
        mods: crate::tabkeys::TabMods,
    ) -> bool {
        // Resolve under a short immutable borrow, then dispatch (the handlers
        // take their own borrows). A plain binding yields one action; a `chain=`
        // binding yields several, run in order.
        let actions = {
            let state = self.0.borrow();
            crate::keybind::resolve_actions(&state.keybinds, key, mods)
        };
        match actions.as_slice() {
            [] => false,
            // A single action: return whether it was performed, so menu-scoped
            // actions (which `dispatch_keybind_action` reports as not-performed)
            // fall through to the menu — preserving pre-chain behaviour.
            [single] => self.dispatch_keybind_action(tab, surface, single),
            // A chained binding is explicitly bound to this trigger: run every
            // action and consume the key.
            many => {
                for action in many {
                    self.dispatch_keybind_action(tab, surface, action);
                }
                true
            }
        }
    }

    /// Resolve `key`+`mods` against the keybind set while the search field is
    /// being edited, performing **only** the search-navigation chords (start /
    /// next / previous / end) and reporting whether one fired.
    ///
    /// This is the search-focused counterpart to [`Self::handle_keybind_chord`].
    /// Non-search chords — clipboard, tab, split, font, and leader sequences — are
    /// deliberately *not* performed here: while the field editor holds focus they
    /// must fall through to it so the search box behaves like a standard macOS
    /// text box (its own copy/paste, and the user's system Ctrl-emacs bindings).
    /// `end_search` keeps its self-gate on an open search so a stray Escape is a
    /// no-op rather than a false consume.
    pub fn handle_search_field_chord(
        &self,
        tab: TabId,
        key: qwertty_term_input::key::Key,
        mods: crate::tabkeys::TabMods,
    ) -> bool {
        use crate::searchkeys::SearchAction;
        use qwertty_term_input::binding::Action as A;
        use qwertty_term_input::binding::action::NavigateSearch;

        let actions = {
            let state = self.0.borrow();
            crate::keybind::resolve_actions(&state.keybinds, key, mods)
        };
        // Only a single, exact search chord is honoured while typing.
        match actions.as_slice() {
            [A::StartSearch] => {
                self.handle_search_action(tab, SearchAction::Start);
                true
            }
            [A::NavigateSearch(NavigateSearch::Next)] => {
                self.handle_search_action(tab, SearchAction::Next);
                true
            }
            [A::NavigateSearch(NavigateSearch::Previous)] => {
                self.handle_search_action(tab, SearchAction::Previous);
                true
            }
            [A::EndSearch] if self.active_search_is_active() => {
                self.handle_search_action(tab, SearchAction::End);
                true
            }
            _ => false,
        }
    }

    /// Map a resolved keybind [`Action`](qwertty_term_input::binding::Action) onto
    /// the existing tab/split/search handlers. Returns `true` if performed (and
    /// should be consumed); `false` for actions handled elsewhere (menu, byte
    /// actions, encoder) so `performKeyEquivalent:` falls through. A resolved
    /// tab/split/search chord is consumed regardless of whether it changed state
    /// (e.g. a tab switch with only one tab), matching the previous tables —
    /// except `end_search`, which falls through unless a search is open so a
    /// plain Escape still reaches the pty.
    fn perform_keybind_chord(
        &self,
        tab: TabId,
        action: &qwertty_term_input::binding::Action,
    ) -> bool {
        use crate::searchkeys::SearchAction;
        use qwertty_term_input::binding::Action as A;
        use qwertty_term_input::binding::action::{
            CloseTabMode, NavigateSearch, SplitDirection, SplitFocusDirection, SplitResizeDirection,
        };

        let split_dir = |d: SplitDirection| match d {
            // The bespoke tables had no "auto"; treat it as a right (vertical) split.
            SplitDirection::Right | SplitDirection::Auto => Direction::Right,
            SplitDirection::Down => Direction::Down,
            SplitDirection::Left => Direction::Left,
            SplitDirection::Up => Direction::Up,
        };

        match action {
            A::PreviousTab => {
                self.handle_tab_action(TabAction::PreviousTab);
                true
            }
            A::NextTab => {
                self.handle_tab_action(TabAction::NextTab);
                true
            }
            A::LastTab => {
                self.handle_tab_action(TabAction::LastTab);
                true
            }
            A::GotoTab(n) => {
                self.handle_tab_action(TabAction::GotoTab(*n));
                true
            }

            A::NewSplit(d) => {
                self.handle_split_action(tab, SplitAction::NewSplit(split_dir(*d)));
                true
            }
            A::GotoSplit(d) => {
                let sa = match d {
                    SplitFocusDirection::Previous => {
                        SplitAction::GotoAdjacent(Sequential::Previous)
                    }
                    SplitFocusDirection::Next => SplitAction::GotoAdjacent(Sequential::Next),
                    SplitFocusDirection::Up => SplitAction::GotoSplit(Direction::Up),
                    SplitFocusDirection::Down => SplitAction::GotoSplit(Direction::Down),
                    SplitFocusDirection::Left => SplitAction::GotoSplit(Direction::Left),
                    SplitFocusDirection::Right => SplitAction::GotoSplit(Direction::Right),
                };
                self.handle_split_action(tab, sa);
                true
            }
            A::ResizeSplit(rs) => {
                let dir = match rs.direction {
                    SplitResizeDirection::Up => Direction::Up,
                    SplitResizeDirection::Down => Direction::Down,
                    SplitResizeDirection::Left => Direction::Left,
                    SplitResizeDirection::Right => Direction::Right,
                };
                self.handle_split_action(tab, SplitAction::ResizeSplit(dir));
                true
            }
            A::ToggleSplitZoom => {
                self.handle_split_action(tab, SplitAction::ToggleZoom);
                true
            }
            A::EqualizeSplits => {
                self.handle_split_action(tab, SplitAction::EqualizeSplits);
                true
            }

            A::StartSearch => {
                self.handle_search_action(tab, SearchAction::Start);
                true
            }
            A::NavigateSearch(NavigateSearch::Next) => {
                self.handle_search_action(tab, SearchAction::Next);
                true
            }
            A::NavigateSearch(NavigateSearch::Previous) => {
                self.handle_search_action(tab, SearchAction::Previous);
                true
            }
            // Gate on an active search so a plain Escape still reaches the pty;
            // when no search is open this falls through to the `_` arm below.
            A::EndSearch if self.active_search_is_active() => {
                self.handle_search_action(tab, SearchAction::End);
                true
            }

            // Scrollback viewport moves (default `cmd`/`shift` + Home/PageUp/
            // PageDown/End). Route to the focused pane's `scrollback_offset`.
            A::ScrollToTop => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::Top);
                true
            }
            A::ScrollToBottom => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::Bottom);
                true
            }
            A::ScrollPageUp => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::PageUp);
                true
            }
            A::ScrollPageDown => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::PageDown);
                true
            }
            A::ScrollPageLines(n) => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::Lines(*n as i32));
                true
            }
            A::ScrollPageFractional(f) => {
                self.scroll_focused_surface(tab, crate::scroll::ScrollTo::Fraction(*f));
                true
            }

            // Clipboard (default `cmd+c` / `cmd+v`). Route to the same handlers
            // the Copy/Paste menu items use — so a user rebinding of these
            // actions works and paste-protection is preserved. We only have a
            // system clipboard (no separate primary selection on macOS), so the
            // `CopyToClipboard` mode param is ignored (plain text) and
            // `PasteFromSelection` falls through.
            A::CopyToClipboard(_) => {
                self.copy_selection_from_active();
                true
            }
            A::PasteFromClipboard => {
                self.paste_into_active();
                true
            }

            // Font size (default `cmd+=`/`cmd+-`/`cmd+0`). Our font-size model
            // steps by a fixed increment, so the upstream point delta folds to a
            // single step up/down.
            A::IncreaseFontSize(_) => {
                self.font_size_active(FontStep::Up);
                true
            }
            A::DecreaseFontSize(_) => {
                self.font_size_active(FontStep::Down);
                true
            }
            A::ResetFontSize => {
                self.font_size_active(FontStep::Reset);
                true
            }

            // Window / tab lifecycle. `CloseSurface` closes the focused pane
            // (a tmux pane → `kill-pane`); `CloseTab(this)` closes the whole tab
            // (a tmux tab → `kill-window`, gap 1). For an ordinary tab both
            // collapse to closing the focused pane (the last pane's collapse
            // closes the tab — today's model). `CloseTab(other/right)` isn't
            // supported yet and falls through.
            A::NewWindow => {
                self.new_window();
                true
            }
            A::NewTab => {
                self.new_tab_in(tab);
                true
            }
            A::CloseSurface => {
                self.close_focused_confirmed(tab);
                true
            }
            A::CloseTab(CloseTabMode::This) => {
                self.close_tab_confirmed(tab);
                true
            }
            A::ToggleQuickTerminal => {
                self.toggle_quick_terminal();
                true
            }
            A::ToggleFullscreen => {
                self.toggle_fullscreen(tab);
                true
            }

            // Dump the focused pane's scrollback / viewport / selection to a temp
            // file and copy/paste/open its path.
            A::WriteScrollbackFile(ws) => {
                if let Some(text) = self.focused_engine_text(tab, |e| Some(e.scrollback_string())) {
                    self.write_screen_action(tab, *ws, &text, "scrollback");
                }
                true
            }
            A::WriteScreenFile(ws) => {
                if let Some(text) = self.focused_engine_text(tab, |e| Some(e.screen_dump())) {
                    self.write_screen_action(tab, *ws, &text, "screen");
                }
                true
            }
            A::WriteSelectionFile(ws) => {
                if let Some(text) = self.focused_engine_text(tab, |e| e.selection_string()) {
                    self.write_screen_action(tab, *ws, &text, "selection");
                }
                true
            }

            // Re-read the config from disk and re-apply the runtime-safe settings
            // (default `cmd+shift+,`).
            A::ReloadConfig => {
                self.reload_config();
                true
            }

            // Everything else (menu actions, byte actions, inactive end_search,
            // unhandled) falls through so the menu / keyDown-encoder path handles
            // it.
            _ => false,
        }
    }

    /// Feed a key to the leader-key sequence state machine (`ctrl+a>c`-style
    /// bindings). Returns `true` if the key was consumed by sequence handling:
    /// it started a sequence (a leader key), continued one (a further leader),
    /// completed one (dispatching its action), or aborted one (an unrecognized
    /// key mid-sequence is swallowed). Returns `false` when the key is not
    /// sequence-related, so normal single-key handling proceeds. Called first in
    /// `performKeyEquivalent:`.
    ///
    /// Deferred vs upstream (follow-ups): the idle **timeout** that auto-cancels a
    /// dangling leader, and **flush-on-abort** (upstream replays the buffered keys
    /// to the terminal; we drop them).
    pub fn handle_key_sequence(
        &self,
        tab: TabId,
        surface: SurfaceId,
        key: qwertty_term_input::key::Key,
        mods: crate::tabkeys::TabMods,
    ) -> bool {
        use crate::keybind::SeqStep;

        // Resolve the step against the current path under a short borrow.
        let (step, in_sequence) = {
            let state = self.0.borrow();
            let path = state.key_sequence.as_deref().unwrap_or(&[]);
            (
                crate::keybind::sequence_step(&state.keybinds, path, key, mods),
                state.key_sequence.is_some(),
            )
        };

        match step {
            // A leader key: enter a new sequence (path empty) or descend an
            // existing one. Either way, consume and wait for the next key.
            SeqStep::Descend(trigger) => {
                self.0
                    .borrow_mut()
                    .key_sequence
                    .get_or_insert_with(Vec::new)
                    .push(trigger);
                true
            }
            // Completing key of an in-progress sequence: dispatch its action(s)
            // (a `chain=` leaf runs several, in order) and end the sequence.
            SeqStep::Leaf(actions) if in_sequence => {
                self.0.borrow_mut().key_sequence = None;
                for action in &actions {
                    self.dispatch_keybind_action(tab, surface, action);
                }
                true
            }
            // Unrecognized key mid-sequence: abort (and swallow the key).
            SeqStep::NoMatch if in_sequence => {
                self.0.borrow_mut().key_sequence = None;
                true
            }
            // Not in a sequence and not a leader — a top-level single-key binding
            // (or nothing). Hand off to the normal single-key path, which routes
            // menu-scoped actions to the menu and byte actions via keyDown.
            SeqStep::Leaf(_) | SeqStep::NoMatch => false,
        }
    }

    /// Dispatch an action resolved from a completed leader sequence: byte actions
    /// (`text:`/`esc:`/`csi:`) write their bytes to the focused surface's pty;
    /// chord actions go through [`Self::perform_keybind_chord`]. Menu-scoped
    /// actions are not dispatched from here yet (they return `false`).
    fn dispatch_keybind_action(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: &qwertty_term_input::binding::Action,
    ) -> bool {
        if let Some(bytes) = crate::keybind::action_bytes(action) {
            let mut state = self.0.borrow_mut();
            if let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            {
                s.snap_to_bottom();
                s.send_pty(&bytes);
            }
            return true;
        }
        self.perform_keybind_chord(tab, action)
    }

    pub fn handle_tab_action(&self, action: TabAction) -> bool {
        // The window we're currently on (the OS key window of the active tab).
        let Some(window) = self.active_window() else {
            return false;
        };

        // The tab group's windows in visual (tab-bar) order. A lone,
        // ungrouped window has no tab group; treat it as a single-tab group of
        // just itself so chords are harmless no-ops (never beep/crash) at 1 tab.
        let (windows, selected): (Vec<Retained<NSWindow>>, Option<Retained<NSWindow>>) =
            match window.tabGroup() {
                Some(group) => (
                    group.windows().iter().collect(),
                    group.selectedWindow().or(Some(window.clone())),
                ),
                None => (vec![window.clone()], Some(window.clone())),
            };
        let count = windows.len();
        if count == 0 {
            return false;
        }

        // Index of the currently selected window in the visual order.
        let selected_idx = selected
            .as_ref()
            .and_then(|sel| windows.iter().position(|w| w == sel))
            .unwrap_or(0);

        // Resolve the target index per upstream semantics.
        let target_idx = match action {
            TabAction::NextTab => {
                if selected_idx + 1 >= count {
                    0
                } else {
                    selected_idx + 1
                }
            }
            TabAction::PreviousTab => {
                if selected_idx == 0 {
                    count - 1
                } else {
                    selected_idx - 1
                }
            }
            // 1-based; clamp to the last tab (upstream `min(N-1, count-1)`).
            TabAction::GotoTab(n) => n.saturating_sub(1).min(count - 1),
            TabAction::LastTab => count - 1,
        };

        // Selecting the same window is a harmless no-op (the 1-tab case). Bring
        // the target to the front; its `windowDidBecomeKey:` resyncs `active`.
        windows[target_idx].makeKeyAndOrderFront(None);
        true
    }

    /// If the user has a `text:` keybind for `key`+`mods`, send its literal
    /// bytes to `surface`'s pty and return `true` (consuming the key so it never
    /// reaches the encoder). Returns `false` if no binding matches, so the caller
    /// proceeds to normal encoding.
    ///
    /// This is the user-keybind counterpart to [`Self::handle_tab_action`] /
    /// [`Self::handle_split_action`]: those intercept built-in nav chords in
    /// `performKeyEquivalent:`; this intercepts arbitrary user `text:` chords in
    /// the `keyDown:` path, BEFORE `interpretKeyEvents` / the encoder, so e.g.
    /// `shift+enter=text:\x1b\r` sends ESC CR instead of the encoder's plain CR.
    /// Sending bytes snaps the pane's viewport to the live area, same as a
    /// normal keystroke.
    pub fn try_text_keybind_to_surface(
        &self,
        tab: TabId,
        surface: SurfaceId,
        key: qwertty_term_input::key::Key,
        mods: crate::tabkeys::TabMods,
    ) -> bool {
        let mut state = self.0.borrow_mut();
        let Some(bytes) = crate::keybind::resolve_text_bytes(&state.keybinds, key, mods) else {
            return false;
        };
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.snap_to_bottom();
            s.send_pty(&bytes);
        }
        true
    }

    /// Encode a raw key event and write it to `surface`'s PTY (within `tab`).
    /// Input isolation: only the focused pane's view is first responder, so this
    /// only ever fires for the pane the user is looking at.
    pub fn encode_key_to_surface(&self, tab: TabId, surface: SurfaceId, raw: &RawKeyEvent) {
        let mut state = self.0.borrow_mut();
        // The user is here, so the bell has done its job (upstream `keyDown`).
        if let Some(t) = state.tabs.get(&tab) {
            t.clear_bell();
        }
        let cfg = state.input_config;
        let clear_on_typing = state.selection_clear_on_typing;
        let vt_kam_allowed = state.vt_kam_allowed;
        // Encode against the target surface. For a display-only tmux pane the
        // encoded bytes can't go to a pty (it has none) — they are returned here
        // and routed to tmux below, after the surface borrow drops.
        let routed: Option<(DisplaySource, Vec<u8>)> = {
            let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            else {
                return;
            };
            // KAM (ANSI mode 2): when `vt-kam-allowed` and the program has
            // enabled `disable_keyboard`, drop the keystroke entirely — the
            // program has asked the terminal to stop accepting keyboard input
            // (upstream `Surface.zig:2699`). Keybindings already ran upstream in
            // `performKeyEquivalent:`, so this only suppresses the encoder path.
            if vt_kam_allowed && s.engine().keyboard_disabled() {
                return;
            }
            let opts = s.engine().key_encode_options();
            let bytes = crate::input::translate::encode_raw(raw, &cfg, opts);
            if bytes.is_empty() {
                return;
            }
            // A key that produced bytes snaps the viewport back to the live
            // area (upstream `scroll-to-bottom.keystroke`, default on). Only
            // scrolled-back panes are affected; this pane is the focused
            // (first-responder) one that received the key.
            s.snap_to_bottom();
            // `selection-clear-on-typing`: a real keystroke drops any
            // selection (upstream clears it on typed input).
            if clear_on_typing {
                s.engine().clear_selection();
                s.gesture.reset();
            }
            match s.display_source() {
                None => {
                    s.send_pty(&bytes);
                    None
                }
                // A display-only tmux pane surface: route below.
                Some(src) => Some((src, bytes)),
            }
        };
        if let Some((src, bytes)) = routed {
            self.route_keys_to_tmux(&mut state, src, surface, &bytes);
        }
    }

    /// Send already-composed text (IME commit) to `surface`'s pty. Committed
    /// text is user input, so it snaps this pane's viewport to the bottom.
    pub fn send_text_to_surface(&self, tab: TabId, surface: SurfaceId, text: &str) {
        let mut state = self.0.borrow_mut();
        // The user is here, so the bell has done its job (upstream `keyDown`).
        if let Some(t) = state.tabs.get(&tab) {
            t.clear_bell();
        }
        let clear_on_typing = state.selection_clear_on_typing;
        let vt_kam_allowed = state.vt_kam_allowed;
        let routed: Option<DisplaySource> = {
            let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            else {
                return;
            };
            // KAM: committed text is keyboard input; suppress it while the
            // program has disabled the keyboard (see `encode_key_to_surface`).
            if vt_kam_allowed && s.engine().keyboard_disabled() {
                return;
            }
            s.snap_to_bottom();
            // `selection-clear-on-typing`: committed text is typed input.
            if clear_on_typing {
                s.engine().clear_selection();
                s.gesture.reset();
            }
            match s.display_source() {
                None => {
                    s.send_pty(text.as_bytes());
                    None
                }
                // Display-only tmux pane surface: route the text to tmux below.
                Some(src) => Some(src),
            }
        };
        if let Some(src) = routed {
            self.route_keys_to_tmux(&mut state, src, surface, text.as_bytes());
        }
    }

    /// Handle a mouse event on a **display-only tmux pane** (ADR 006 slice 5d):
    /// drive left-button selection directly on the Viewer's pane `Terminal`,
    /// since this surface's own engine is empty. Returns `true` if `surface` is
    /// a display pane and the event was consumed — the caller then skips the
    /// normal engine-selection / mouse-reporting path. `false` for an ordinary
    /// pane. Selection is linear (or rectangular with option held); word/line
    /// double-click and mouse *reporting* into the pane remain future work.
    #[allow(clippy::too_many_arguments)]
    fn tmux_pane_mouse(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: qwertty_term_input::mouse::Action,
        button: Option<qwertty_term_input::mouse::Button>,
        mods: qwertty_term_input::key_mods::Mods,
        x: f32,
        y: f32,
        pressed: Option<bool>,
        copy_on_select: bool,
    ) -> bool {
        use qwertty_term_input::mouse::{Action, Button};
        enum Op {
            Clear,
            Extend {
                anchor: (usize, usize, usize),
                current: (usize, usize, usize),
                rectangle: bool,
            },
            Release,
        }
        use qwertty_term_input::mouse_encode::{MouseEvent, MouseFormat};
        let mut state = self.0.borrow_mut();

        // Step 0: mouse REPORTING. If the pane's program has mouse tracking on
        // (read off the Viewer's pane terminal — this surface's engine is empty)
        // and shift isn't held (shift forces local selection, matching the normal
        // path), encode the event against the pane's mode and deliver it to the
        // pane as `send-keys` instead of selecting. Covers any button, so a
        // mouse-driven TUI (vim, htop, …) inside a pane receives clicks/drags.
        let Some((src, cols, rows, cell_w, cell_h, button_down)) = (|| {
            let s = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))?;
            let src = s.display_source()?; // ordinary pane — not handled here.
            if let Some(p) = pressed {
                s.mouse_button_down = p;
            }
            Some((
                src,
                s.cols,
                s.rows,
                s.font.cell_width,
                s.font.cell_height,
                s.mouse_button_down,
            ))
        })() else {
            return false;
        };
        let (event_mode, format) = state
            .tabs
            .get(&src.control_tab)
            .and_then(|ct| ct.surfaces.get(&src.control_surface))
            .and_then(|cs| cs.tmux_session())
            .and_then(|sess| sess.pane_terminal(surface))
            .map(|t| {
                (
                    crate::engine::terminal_mouse_event(t),
                    crate::engine::terminal_mouse_format(t),
                )
            })
            .unwrap_or((MouseEvent::None, MouseFormat::X10));
        if event_mode != MouseEvent::None && !mods.shift {
            let bytes = {
                let Some(s) = state
                    .tabs
                    .get_mut(&tab)
                    .and_then(|t| t.surfaces.get_mut(&surface))
                else {
                    return true;
                };
                let ctx = crate::input::mouse::MouseContext {
                    event_mode,
                    format,
                    screen_width: (cols * cell_w as usize) as f64,
                    screen_height: (rows * cell_h as usize) as f64,
                    cell_width: cell_w as f64,
                    cell_height: cell_h as f64,
                    any_button_pressed: button_down,
                };
                crate::input::mouse::encode(
                    action,
                    button,
                    mods,
                    x,
                    y,
                    &ctx,
                    &mut s.last_mouse_cell,
                )
            };
            if !bytes.is_empty() {
                self.route_keys_to_tmux(&mut state, src, surface, &bytes);
            }
            // Reporting owns the pointer: drop any local selection + drag state.
            if let Some(pt) = state
                .tabs
                .get_mut(&src.control_tab)
                .and_then(|t| t.surfaces.get_mut(&src.control_surface))
                .and_then(|cs| cs.tmux.as_mut())
                .and_then(|sess| sess.pane_terminal_mut(surface))
            {
                pt.clear_selection();
            }
            if let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            {
                s.pane_sel_anchor = None;
            }
            return true;
        }

        // Step 1: on the display pane, update the drag anchor / button state and
        // decide the op. Bail (not handled) for an ordinary pty pane.
        let (src, op) = {
            let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            else {
                return false;
            };
            let Some(src) = s.display_source() else {
                return false; // ordinary pane — not handled here.
            };
            if let Some(p) = pressed {
                s.mouse_button_down = p;
            }
            // Only the left button drives selection; still consume every other
            // button/event on a display pane (no pty to report to; hover/links
            // use the empty engine) so the normal path is fully bypassed.
            if button != Some(Button::Left) {
                return true;
            }
            let (col, row) = s.cell_at_clamped(x, y);
            let cur = (col, row, s.scrollback_offset);
            let op = match action {
                Action::Press => {
                    s.pane_sel_anchor = Some(cur);
                    Op::Clear
                }
                Action::Motion => {
                    if !s.mouse_button_down {
                        return true;
                    }
                    match s.pane_sel_anchor {
                        Some(anchor) => Op::Extend {
                            anchor,
                            current: cur,
                            rectangle: mods.alt,
                        },
                        None => return true,
                    }
                }
                Action::Release => {
                    s.pane_sel_anchor = None;
                    Op::Release
                }
            };
            (src, op)
        };
        // Step 2: apply the op to the Viewer's pane terminal (a separate
        // surface, so this is a sequential — not aliasing — borrow).
        let Some(pt) = state
            .tabs
            .get_mut(&src.control_tab)
            .and_then(|t| t.surfaces.get_mut(&src.control_surface))
            .and_then(|cs| cs.tmux.as_mut())
            .and_then(|sess| sess.pane_terminal_mut(surface))
        else {
            return true;
        };
        match op {
            Op::Clear => pt.clear_selection(),
            Op::Extend {
                anchor,
                current,
                rectangle,
            } => {
                if let (Some(a), Some(b)) = (
                    pt.window_to_screen_point(anchor.0, anchor.1, anchor.2),
                    pt.window_to_screen_point(current.0, current.1, current.2),
                ) {
                    pt.select_screen_points(a, b, rectangle);
                }
            }
            Op::Release => {
                if copy_on_select && let Some(text) = pt.selection_text(true) {
                    crate::clipboard::write(&text);
                }
            }
        }
        true
    }

    /// Encode a mouse event (view-space pixels, relative to *this pane's* grid)
    /// against `surface`'s live mouse tracking mode/format and write it to the
    /// PTY. Mouse coordinates are per-pane because each pane view is flipped and
    /// its `locationInWindow` is converted to the pane view's own space, so the
    /// grid origin is the pane's top-left, not the window's.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse_to_surface(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: qwertty_term_input::mouse::Action,
        button: Option<qwertty_term_input::mouse::Button>,
        mods: qwertty_term_input::key_mods::Mods,
        x: f32,
        y: f32,
        pressed: Option<bool>,
    ) {
        let (copy_on_select, mouse_interval, mouse_shift_capture) = {
            let s = self.0.borrow();
            (s.copy_on_select, s.mouse_interval, s.mouse_shift_capture)
        };
        // A display-only tmux pane routes selection to the Viewer's pane
        // terminal (its own engine is empty); handle it there and bypass the
        // normal engine-selection / mouse-reporting path below.
        if self.tmux_pane_mouse(
            tab,
            surface,
            action,
            button,
            mods,
            x,
            y,
            pressed,
            copy_on_select,
        ) {
            return;
        }
        let mut state = self.0.borrow_mut();
        let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        else {
            return;
        };
        if let Some(p) = pressed {
            s.mouse_button_down = p;
        }

        // R7: track which cell the mouse is over so the renderer can underline
        // a hovered OSC8 link. On any motion, update `hovered_cell` (`None` when
        // outside the grid); the render pace tick reads it and forces a rebuild
        // when it changes. Independent of mouse reporting / selection.
        if action == qwertty_term_input::mouse::Action::Motion {
            let hovered = s.cell_at(x, y);
            s.hovered_cell = hovered;
        }

        // R7 slice 3: cmd+click opens the link under the pointer (OSC8 or a
        // regex-detected URL) and consumes the event, so it doesn't also start a
        // selection or send a mouse report. Matches the hover-underline affordance.
        if action == qwertty_term_input::mouse::Action::Press
            && button == Some(qwertty_term_input::mouse::Button::Left)
            && mods.super_
            && let Some((col, row)) = s.cell_at(x, y)
        {
            let url = {
                let engine = s.engine();
                let snap = engine.snapshot_window(s.scrollback_offset);
                url_at_cell(&snap, col, row, s.link_osc8)
            };
            if let Some(url) = url {
                // An alert can swallow the button's release, and it runs its own event loop, which
                // can re-enter the controller. So forget the press and drop the borrow first.
                s.mouse_button_down = false;
                let mtm = state.mtm;
                drop(state);
                self.open_link(&url, mtm);
                return;
            }
        }

        if button == Some(qwertty_term_input::mouse::Button::Left) {
            let reporting_active =
                s.engine().mouse_event() != qwertty_term_input::mouse_encode::MouseEvent::None;
            // Shift overrides mouse reporting for selection, unless
            // `mouse-shift-capture` (combined with the program's XTSHIFTESCAPE
            // request) lets the program capture shift instead (upstream
            // `Surface.zig:3788-3790` + `mouseShiftCapture`).
            let shift_captured = mouse_shift_capture.captures(s.engine().mouse_shift_capture());
            let selection_allowed = !reporting_active || (mods.shift && !shift_captured);
            if selection_allowed {
                match action {
                    qwertty_term_input::mouse::Action::Press => {
                        s.selection_press(mods, x, y, mouse_interval);
                    }
                    qwertty_term_input::mouse::Action::Motion => {
                        if s.mouse_button_down {
                            // Rectangle select: option held (macOS —
                            // `surface_mouse.zig:121-126`).
                            s.selection_drag(x, y, mods.alt);
                        }
                    }
                    qwertty_term_input::mouse::Action::Release => {
                        s.selection_release(x, y, copy_on_select);
                    }
                }
            } else if action == qwertty_term_input::mouse::Action::Press {
                // Mouse reporting captured the press: the program owns the
                // pointer, so clear the selection and the click sequence
                // (upstream `Surface.zig:3908-3915`).
                s.engine().clear_selection();
                s.gesture.reset();
            }
        }

        let (event_mode, format) = {
            let engine = s.engine();
            (engine.mouse_event(), engine.mouse_format())
        };
        let ctx = crate::input::mouse::MouseContext {
            event_mode,
            format,
            screen_width: (s.cols * s.font.cell_width as usize) as f64,
            screen_height: (s.rows * s.font.cell_height as usize) as f64,
            cell_width: s.font.cell_width as f64,
            cell_height: s.font.cell_height as f64,
            any_button_pressed: s.mouse_button_down,
        };
        let bytes =
            crate::input::mouse::encode(action, button, mods, x, y, &ctx, &mut s.last_mouse_cell);
        if !bytes.is_empty() {
            s.send_pty(&bytes);
        }
    }

    /// Route one wheel event to `surface` within `tab`. Runs the wheel-scroll
    /// decision ladder (report / alternate-scroll cursor keys / scrollback
    /// viewport) against that pane's live mode state; each pane owns its own
    /// scrollback offset so panes scroll independently. `yoff` is the raw
    /// vertical scroll (positive = up), `precision` whether it's a trackpad
    /// (pixel) delta, `mods` the live modifiers (for the reporting path).
    pub fn wheel_to_surface(
        &self,
        tab: TabId,
        surface: SurfaceId,
        yoff: f64,
        precision: bool,
        mods: qwertty_term_input::key_mods::Mods,
    ) {
        let mult = self.0.borrow().scroll_multiplier;
        // A display-only tmux pane's own engine is empty, so it can't clamp the
        // scrollback viewport — the real history lives in the Viewer's pane
        // `Terminal`. Resolve its scrollback length (read borrow) and hand it to
        // `apply_wheel` as the clamp bound; `None` for an ordinary pty pane.
        let display_max = {
            let state = self.0.borrow();
            state
                .tabs
                .get(&tab)
                .and_then(|t| t.surfaces.get(&surface))
                .and_then(|s| s.display_source())
                .and_then(|src| {
                    state
                        .tabs
                        .get(&src.control_tab)
                        .and_then(|ct| ct.surfaces.get(&src.control_surface))
                        .and_then(|cs| cs.tmux_session())
                        .and_then(|sess| sess.pane_terminal(surface))
                        .map(|term| term.scrollback_len())
                })
        };
        let mut state = self.0.borrow_mut();
        if let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        {
            s.apply_wheel(yoff, precision, mods, mult, display_max);
        }
    }

    /// The configured `right-click-action`.
    pub fn right_click_action(&self) -> crate::context_menu::RightClickAction {
        self.0.borrow().right_click_action
    }

    /// Whether hovering a pane focuses it (`focus-follows-mouse`).
    pub fn focus_follows_mouse(&self) -> bool {
        self.0.borrow().focus_follows_mouse
    }

    /// Handle a middle-click on `surface` per `middle-click-action`:
    /// `primary-paste` pastes the current selection into the pane (through the
    /// hardened paste path); `ignore` does nothing.
    pub fn middle_click(&self, tab: TabId, surface: SurfaceId) {
        use crate::config::MiddleClickAction as MCA;
        if self.0.borrow().middle_click_action != MCA::PrimaryPaste {
            return;
        }
        if let Some(text) = self.surface_selection_string(tab, surface) {
            self.paste_text(tab, surface, &text);
        }
    }

    /// The context-menu item titles for a surface (smoke/test): actionable
    /// items by title, separators as `"---"`. Built from the same pure model
    /// the view uses, so it mirrors what a right-click would show.
    pub fn context_menu_titles(&self, tab: TabId, surface: SurfaceId) -> Vec<String> {
        let has_selection = self.surface_has_selection(tab, surface);
        crate::context_menu::context_items(has_selection)
            .into_iter()
            .map(|item| match item {
                crate::context_menu::ContextItem::Separator => "---".to_string(),
                crate::context_menu::ContextItem::Action(a) => a.title().to_string(),
            })
            .collect()
    }

    /// Whether `mouse-hide-while-typing` is enabled.
    pub fn mouse_hide_while_typing(&self) -> bool {
        self.0.borrow().mouse_hide_while_typing
    }

    /// Whether `surface` in `tab` currently has a text selection (gates the
    /// context menu's Copy item).
    pub fn surface_has_selection(&self, tab: TabId, surface: SurfaceId) -> bool {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.engine().selection().is_some())
            .unwrap_or(false)
    }

    /// Whether `surface` in `tab` has mouse reporting active — when it does, a
    /// right-click belongs to the program, so we suppress the context menu
    /// (matching upstream `mouseCaptured`).
    pub fn surface_reporting_active(&self, tab: TabId, surface: SurfaceId) -> bool {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.surfaces.get(&surface))
            .map(|s| s.engine().mouse_event() != qwertty_term_input::mouse_encode::MouseEvent::None)
            .unwrap_or(false)
    }

    /// Perform a context-menu [`ContextAction`](crate::context_menu::ContextAction)
    /// against the right-clicked pane: copy its selection, paste into it, split
    /// it, or close it. Focuses the pane first so split/close act on it.
    pub fn context_menu_action(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: crate::context_menu::ContextAction,
    ) {
        use crate::context_menu::ContextAction as CA;
        // Focus the target pane so splits/close operate on it (and a following
        // paste goes to the right pty).
        self.focus_surface_in_tab(tab, surface);
        match action {
            CA::Copy => self.copy_surface_selection(tab, surface),
            CA::Paste => self.paste_into_surface(tab, surface),
            CA::SplitRight | CA::SplitLeft | CA::SplitDown | CA::SplitUp => {
                if let Some(dir) = action.split_direction() {
                    self.handle_split_action(tab, SplitAction::NewSplit(dir));
                }
            }
            CA::ClosePane => {
                // Gated by `confirm-close-surface` when a process is running.
                if self.confirm_close_surface(tab, surface) {
                    self.close_surface(tab, surface);
                }
            }
        }
    }

    /// The direct (non-menu) right-click actions: `paste` / `copy` /
    /// `copy-or-paste`. `ignore` and `context-menu` are handled elsewhere.
    pub fn right_click_direct(&self, tab: TabId, surface: SurfaceId) {
        use crate::context_menu::RightClickAction as RCA;
        match self.right_click_action() {
            RCA::Paste => self.paste_into_surface(tab, surface),
            RCA::Copy => self.copy_surface_selection(tab, surface),
            RCA::CopyOrPaste => {
                if self.surface_has_selection(tab, surface) {
                    self.copy_surface_selection(tab, surface);
                } else {
                    self.paste_into_surface(tab, surface);
                }
            }
            RCA::ContextMenu | RCA::Ignore => {}
        }
    }

    /// The resolved click-repeat interval (the `click-repeat-interval` config
    /// value if set, else the OS/default) — the observable proof the config key
    /// is wired into double/triple-click detection (smoke/test).
    pub fn mouse_interval(&self) -> std::time::Duration {
        self.0.borrow().mouse_interval
    }
}
