//! Keys, shortcuts and the mouse.

use super::*;

/// Whether the mouse is for selecting text and opening links, not for the program: if the program
/// didn't ask for it, or while Shift is down, unless the program gets that too (`mouse-shift-capture`
/// and XTSHIFTESCAPE).
fn mouse_is_ours(
    engine: &Engine,
    shift_capture: crate::config::MouseShiftCapture,
    mods: qwertty_term_input::key_mods::Mods,
) -> bool {
    !engine.mouse_reporting()
        || (mods.shift && !shift_capture.captures(engine.mouse_shift_capture()))
}

/// Open the config file in the default text editor, as upstream's app does.
fn open_config() {
    let Some(path) = crate::config::path_to_edit() else {
        return;
    };
    let mut open = std::process::Command::new("open");
    if let Err(err) = open.arg("-t").arg(&path).spawn() {
        eprintln!("cannot open {}: {err}", path.display());
    }
}

impl ControllerState {
    /// The input settings for `raw`. The keyboard layout can change at any time, so this asks for
    /// it again, but only for keys with Option, because nothing else needs it.
    fn input_config(&self, raw: &RawKeyEvent) -> InputConfig {
        InputConfig::new(self.option_as_alt, || {
            raw.option.then(crate::view::keyboard_layout_id).flatten()
        })
    }
}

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
    /// Resolve a chord against the keybind [`Set`] and, if
    /// it maps to a tab/split/search action this seam handles, perform it.
    /// Returns `true` if the chord was consumed. This is the unified replacement
    /// for the bespoke `tabkeys`/`splitkeys`/`searchkeys` resolve tables: the
    /// lookup is the ported `Set` (`default_set()` + user config), the dispatch
    /// is [`Self::perform_keybind_chord`]. Called from `performKeyEquivalent:`.
    pub fn handle_keybind_chord(
        &self,
        tab: TabId,
        surface: SurfaceId,
        chord: crate::keybind::Chord,
    ) -> bool {
        // Resolve under a short immutable borrow, then dispatch (the handlers
        // take their own borrows). A plain binding yields one action; a `chain=`
        // binding yields several, run in order.
        let actions = {
            let state = self.0.borrow();
            crate::keybind::resolve_actions(&state.keybinds, chord)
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

    /// Resolve `chord` against the keybind set while the search field is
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
    pub fn handle_search_field_chord(&self, tab: TabId, chord: crate::keybind::Chord) -> bool {
        use crate::searchkeys::SearchAction;
        use qwertty_term_input::binding::Action as A;
        use qwertty_term_input::binding::action::NavigateSearch;

        let actions = {
            let state = self.0.borrow();
            crate::keybind::resolve_actions(&state.keybinds, chord)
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
            // actions works and paste-protection is preserved. The
            // `CopyToClipboard` mode param is ignored (plain text).
            A::CopyToClipboard(_) => {
                self.copy_focused_selection(tab);
                true
            }
            A::PasteFromClipboard => {
                self.paste_into_focused(tab);
                true
            }
            A::PasteFromSelection => self.paste_selection_into_focused(tab),

            // Font size (default `cmd+=`/`cmd+-`/`cmd+0`). Our font-size model
            // steps by a fixed increment, so the upstream point delta folds to a
            // single step up/down.
            A::IncreaseFontSize(_) => {
                self.step_font_size(tab, FontStep::Up);
                true
            }
            A::DecreaseFontSize(_) => {
                self.step_font_size(tab, FontStep::Down);
                true
            }
            A::ResetFontSize => {
                self.step_font_size(tab, FontStep::Reset);
                true
            }

            // Window / tab lifecycle. `CloseSurface` closes the focused pane, which in a tmux pane
            // is a `kill-pane`.
            A::NewTab => {
                self.new_tab_in(tab);
                true
            }
            A::CloseSurface => {
                self.close_focused_confirmed(tab);
                true
            }
            A::CloseTab(mode) => {
                let scope = match mode {
                    CloseTabMode::This => CloseScope::Tab,
                    CloseTabMode::Other => CloseScope::OtherTabs,
                    CloseTabMode::Right => CloseScope::TabsToTheRight,
                };
                self.close_confirmed(tab, scope);
                true
            }
            A::CloseWindow => {
                self.close_confirmed(tab, CloseScope::Window);
                true
            }
            A::CloseAllWindows => {
                self.close_confirmed(tab, CloseScope::AllWindows);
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

            A::MoveTabToNewWindow => self.move_tab_to_new_window(tab),

            // Anything else that isn't done here, such as `end_search` without a search, falls
            // through to the program.
            _ => self.perform_app_action(action),
        }
    }

    /// Do an action that needs no tab. Returns whether `action` is one.
    pub(super) fn perform_app_action(&self, action: &qwertty_term_input::binding::Action) -> bool {
        use qwertty_term_input::binding::Action as A;
        match action {
            A::NewWindow => {
                self.new_window();
            }
            A::ToggleQuickTerminal => self.toggle_quick_terminal(),
            // The default text editor opens the config.
            A::OpenConfig => open_config(),
            // Only the settings that can change while the app runs.
            A::ReloadConfig => self.reload_config(),
            A::SetWindowTheme(theme) => self.set_window_theme(*theme),
            A::Quit => {
                let mtm = self.0.borrow().mtm;
                NSApplication::sharedApplication(mtm).terminate(None);
            }
            _ => return false,
        }
        true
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
        chord: crate::keybind::Chord,
    ) -> bool {
        use crate::keybind::SeqStep;

        // Resolve the step against the current path under a short borrow.
        let (step, in_sequence) = {
            let state = self.0.borrow();
            let path = state.key_sequence.as_deref().unwrap_or(&[]);
            (
                crate::keybind::sequence_step(&state.keybinds, path, chord),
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
    /// chord actions go through [`Self::perform_keybind_chord`].
    pub(super) fn dispatch_keybind_action(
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
        self.perform_terminal_action(tab, surface, action)
            .unwrap_or_else(|| self.perform_keybind_chord(tab, action))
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

    /// If the user has a `text:` keybind for `chord`, send its literal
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
        chord: crate::keybind::Chord,
    ) -> bool {
        let mut state = self.0.borrow_mut();
        let Some(bytes) = crate::keybind::resolve_text_bytes(&state.keybinds, chord) else {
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

    /// Whether the Option key held in `raw` acts as Alt.
    pub fn option_is_alt(&self, raw: &RawKeyEvent) -> bool {
        raw.option
            && crate::input::translate::option_is_alt(raw, &self.0.borrow().input_config(raw))
    }

    /// Encode a raw key event and write it to `surface`'s PTY (within `tab`).
    /// Input isolation: only the focused pane's view is first responder, so this
    /// only ever fires for the pane the user is looking at.
    pub fn encode_key_to_surface(&self, tab: TabId, surface: SurfaceId, raw: &RawKeyEvent) {
        let mut state = self.0.borrow_mut();
        // The user is here, so the bell has done its job (upstream `keyDown`, so not for a release
        // or a modifier key).
        if !raw.is_up
            && !raw.is_modifier()
            && let Some(t) = state.tabs.get(&tab)
        {
            t.clear_bell();
        }
        let cfg = state.input_config(raw);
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
            // (first-responder) one that received the key. Modifier keys, which
            // some programs ask for, do neither this nor the next step.
            if !raw.is_modifier() {
                s.snap_to_bottom();
                // `selection-clear-on-typing`: a real keystroke drops any
                // selection (upstream clears it on typed input).
                if clear_on_typing {
                    s.engine().clear_selection();
                    s.gesture.reset();
                }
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

    /// Send text without a key to `surface`, as an input method does.
    pub fn send_text_to_surface(&self, tab: TabId, surface: SurfaceId, text: &str) {
        self.encode_key_to_surface(tab, surface, &RawKeyEvent::committed_text(text));
    }

    /// Composing text counts as typing for `selection-clear-on-typing`, although nothing is sent
    /// yet (upstream `preeditCallback`).
    pub fn composing_in_surface(&self, tab: TabId, surface: SurfaceId) {
        let mut state = self.0.borrow_mut();
        let clear_on_typing = state.selection_clear_on_typing;
        let tab = state.tabs.get_mut(&tab);
        if let Some(s) = tab.and_then(|t| t.surfaces.get_mut(&surface))
            && clear_on_typing
        {
            s.engine().clear_selection();
            s.gesture.reset();
        }
    }

    /// The mouse left `surface`. A drag goes on outside of it.
    pub fn mouse_left(&self, tab: TabId, surface: SurfaceId) {
        let mut state = self.0.borrow_mut();
        let tab = state.tabs.get_mut(&tab);
        if let Some(s) = tab.and_then(|t| t.surfaces.get_mut(&surface)) {
            s.pointer = None;
            s.hovered_cell = None;
        }
    }

    /// Update the link under the mouse, after a movement or when a modifier key changes. Links
    /// react to Command alone (upstream `linkAtPos`, `Surface.zig:4507`).
    pub fn hover_links(
        &self,
        tab: TabId,
        surface: SurfaceId,
        mods: qwertty_term_input::key_mods::Mods,
    ) {
        use qwertty_term_input::mouse::Button;
        let mut state = self.0.borrow_mut();
        let shift_capture = state.mouse_shift_capture;
        let tab = state.tabs.get_mut(&tab);
        let Some(s) = tab.and_then(|t| t.surfaces.get_mut(&surface)) else {
            return;
        };
        let is_active = {
            let engine = s.engine();
            // Shift only counts as a modifier if it isn't what takes the mouse from the program.
            let shift = mods.shift && !engine.mouse_reporting();
            mouse_is_ours(&engine, shift_capture, mods)
                && mods.super_
                && !(mods.ctrl || mods.alt || shift)
        };
        let cell = s.pointer.and_then(|(x, y)| s.cell_at(x, y));
        // A click that moves on to another cell isn't for the link.
        let is_drag = s.held_buttons.contains(Button::Left) && cell != s.hovered_cell;
        s.hovered_cell = cell.filter(|_| is_active && !is_drag);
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
        selection_copy: SelectionCopy,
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
            Some((
                src,
                s.cols,
                s.rows,
                s.font.cell_width,
                s.font.cell_height,
                s.held_buttons.any(),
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
            .map(|t| (t.flags.mouse_event, t.flags.mouse_format))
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
                    if !s.held_buttons.contains(Button::Left) {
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
                selection_copy.copy(|trim| pt.selection_text(trim));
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
    ) {
        use qwertty_term_input::mouse::{Action, Button};

        let (selection_copy, mouse_interval) = {
            let s = self.0.borrow();
            (s.selection_copy(), s.mouse_interval)
        };
        let button = {
            let mut state = self.0.borrow_mut();
            let Some(s) = state
                .tabs
                .get_mut(&tab)
                .and_then(|t| t.surfaces.get_mut(&surface))
            else {
                return;
            };
            s.pointer = Some((x, y));
            s.held_buttons.update(action, button);
            match action {
                Action::Motion => s.held_buttons.first(),
                _ => button,
            }
        };
        // A display-only tmux pane routes selection to the Viewer's pane
        // terminal (its own engine is empty); handle it there and bypass the
        // normal engine-selection / mouse-reporting path below.
        if self.tmux_pane_mouse(tab, surface, action, button, mods, x, y, selection_copy) {
            return;
        }
        if action == Action::Motion {
            self.hover_links(tab, surface, mods);
        }
        let mut state = self.0.borrow_mut();
        let shift_capture = state.mouse_shift_capture;
        let Some(s) = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface))
        else {
            return;
        };
        let (event_mode, format, links_active) = {
            let engine = s.engine();
            let links_active = mouse_is_ours(&engine, shift_capture, mods);
            (engine.mouse_event(), engine.mouse_format(), links_active)
        };

        // R7 slice 3: cmd+click opens the link under the pointer (OSC8 or a
        // regex-detected URL) and consumes the event, so it doesn't also start a
        // selection or send a mouse report. Matches the hover-underline affordance.
        if action == qwertty_term_input::mouse::Action::Press
            && button == Some(qwertty_term_input::mouse::Button::Left)
            && mods.super_
            && links_active
            && let Some((col, row)) = s.cell_at(x, y)
        {
            let url = {
                let engine = s.engine();
                engine
                    .line_at(col, row, s.scrollback_offset)
                    .and_then(|(rows, row)| url_at_cell(&rows, col, row, s.link_osc8))
            };
            if let Some(url) = url {
                // An alert can swallow the button's release, and it runs its own event loop, which
                // can re-enter the controller. So forget the press and drop the borrow first.
                s.held_buttons = Default::default();
                let mtm = state.mtm;
                drop(state);
                self.open_link(&url, mtm);
                return;
            }
        }

        // Shift keeps the mouse from the program, so that text can be selected, but a movement
        // without a button is always reported (upstream `Surface.zig:4840`, `:4125`).
        let is_ours = links_active && (action != Action::Motion || s.held_buttons.any());
        let is_reported =
            event_mode != qwertty_term_input::mouse_encode::MouseEvent::None && !is_ours;
        if s.held_buttons.contains(Button::Left) || button == Some(Button::Left) {
            match action {
                Action::Press if button != Some(Button::Left) || is_reported => {}
                Action::Press => s.selection_press(mods, x, y, mouse_interval),
                Action::Motion if is_reported => {}
                // Rectangle select: option held (macOS — `surface_mouse.zig:121-126`).
                Action::Motion => s.selection_drag(x, y, mods.alt),
                Action::Release if button != Some(Button::Left) => {}
                Action::Release => s.selection_release(x, y, selection_copy),
            }
        }
        if !is_reported {
            return;
        }
        if action != Action::Motion {
            // The program has the mouse, so drop the selection and the click sequence (upstream
            // `Surface.zig:4130`).
            s.engine().clear_selection();
            s.gesture.reset();
        }

        let ctx = crate::input::mouse::MouseContext {
            event_mode,
            format,
            screen_width: (s.cols * s.font.cell_width as usize) as f64,
            screen_height: (s.rows * s.font.cell_height as usize) as f64,
            cell_width: s.font.cell_width as f64,
            cell_height: s.font.cell_height as f64,
            any_button_pressed: s.held_buttons.any(),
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
    /// `primary-paste` pastes the selection clipboard into the pane (through the
    /// hardened paste path); `ignore` does nothing.
    pub fn middle_click(&self, tab: TabId, surface: SurfaceId) {
        use crate::config::MiddleClickAction as MCA;
        if self.0.borrow().middle_click_action != MCA::PrimaryPaste {
            return;
        }
        self.paste_selection_into_surface(tab, surface);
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

    /// The focused pane of `tab`.
    fn focused_surface_of(&self, tab: TabId) -> Option<SurfaceId> {
        self.0.borrow().tabs.get(&tab).map(|t| t.tree.focused())
    }

    fn copy_focused_selection(&self, tab: TabId) {
        if let Some(surface) = self.focused_surface_of(tab) {
            self.copy_surface_selection(tab, surface);
        }
    }

    fn paste_into_focused(&self, tab: TabId) {
        if let Some(surface) = self.focused_surface_of(tab) {
            self.paste_into_surface(tab, surface);
        }
    }

    /// Returns whether there was something to paste.
    fn paste_selection_into_focused(&self, tab: TabId) -> bool {
        self.focused_surface_of(tab)
            .is_some_and(|surface| self.paste_selection_into_surface(tab, surface))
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

    /// Whether a click in `surface` with `mods` goes to the program. If so, there is no context
    /// menu or other action of the app.
    pub fn surface_reporting_active(
        &self,
        tab: TabId,
        surface: SurfaceId,
        mods: qwertty_term_input::key_mods::Mods,
    ) -> bool {
        let state = self.0.borrow();
        let pane = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface));
        pane.is_some_and(|s| !mouse_is_ours(&s.engine(), state.mouse_shift_capture, mods))
    }

    /// Perform a context-menu [`ContextAction`](crate::context_menu::ContextAction)
    /// against the right-clicked pane, as its shortcut would. Focuses the pane first so
    /// split/close act on it.
    pub fn context_menu_action(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: crate::context_menu::ContextAction,
    ) {
        self.focus_surface_in_tab(tab, surface);
        self.dispatch_keybind_action(tab, surface, &action.action());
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

#[cfg(test)]
pub(super) mod tests {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSEvent, NSEventType};

    use super::*;

    thread_local! {
        static SENT: RefCell<Vec<(SurfaceId, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    }

    /// Records what a pane sends to its program.
    pub(in crate::app) fn record(surface: SurfaceId, bytes: &[u8]) {
        SENT.with_borrow_mut(|sent| sent.push((surface, bytes.to_vec())));
    }

    /// What was sent since the last call, as text, for each pane.
    pub(in crate::app) fn sent() -> Vec<(u64, String)> {
        SENT.take()
            .into_iter()
            .map(|(surface, bytes)| (surface.0, String::from_utf8(bytes).unwrap()))
            .collect()
    }

    pub(in crate::app) fn event(
        kind: NSEventType,
        flags: NSEventModifierFlags,
        characters: &str,
        keycode: u16,
    ) -> Retained<objc2_app_kit::NSEvent> {
        let characters = NSString::from_str(characters);
        // SAFETY: the arguments have the types that this method declares, and a context may be nil.
        let event: Option<Retained<objc2_app_kit::NSEvent>> = unsafe {
            msg_send![
                objc2::class!(NSEvent),
                keyEventWithType: kind,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: 1.0_f64,
                windowNumber: 0_isize,
                context: std::ptr::null::<AnyObject>(),
                characters: &*characters,
                charactersIgnoringModifiers: &*characters,
                isARepeat: false,
                keyCode: keycode,
            ]
        };
        event.unwrap()
    }

    /// Two panes without programs, in a window that is never shown. The second has the focus.
    pub(in crate::app) fn two_panes(
        controller: &Controller,
        mtm: MainThreadMarker,
    ) -> (TabId, [Retained<TerminalView>; 2]) {
        let tab = controller.0.borrow_mut().registry.add();
        let source = DisplaySource {
            control_tab: tab,
            control_surface: SurfaceId(99),
        };
        let container = crate::splitview::SplitContainer::new(
            mtm,
            controller,
            tab,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0)),
        );
        let mut surfaces = HashMap::new();
        let views = [SurfaceId(0), SurfaceId(1)].map(|id| {
            let mut surface = controller
                .build_display_surface(mtm, tab, id, 1.0, source)
                .unwrap();
            surface.display = None;
            container.addSubview(&surface.view);
            let view = surface.view.clone();
            surfaces.insert(id, surface);
            view
        });
        let window = make_window(
            mtm,
            &container,
            NSWindowTabbingMode::Disallowed,
            crate::config::MacTitlebarStyle::Tabs,
        );
        let strip = TabStrip::install(&window, &container, controller.clone(), tab, (0, 0, 0));
        assert!(!window.isVisible());
        assert!(window.makeFirstResponder(Some(&views[1])));
        let mut tree = SplitTree::leaf(SurfaceId(0));
        tree.split(SurfaceId(1), Direction::Right);
        let tab_state = Tab {
            tree,
            surfaces,
            window,
            container,
            strip: Some(strip),
            dividers: Vec::new(),
            _window_delegate: WindowDelegate::new(mtm, controller.clone(), tab),
            next_surface: 2,
            created: std::time::Instant::now(),
            last_title: RefCell::new(String::new()),
            last_subtitle: RefCell::new(String::new()),
            bell_ringing: Cell::new(false),
            resize_overlay: RefCell::new(None),
            resize_overlay_deadline: Cell::new(None),
        };
        controller.0.borrow_mut().tabs.insert(tab, tab_state);
        (tab, views)
    }

    const ON_MAIN_THREAD: &str = "QWERTTY_TERM_TEST_KEY_EVENTS";

    /// Real key events, through AppKit and the current keyboard layout, to the bytes that a
    /// program gets. No window is shown.
    ///
    /// AppKit needs the main thread, which the test runner keeps for itself. So this starts the
    /// test binary again, and `BEFORE_MAIN` runs the check there instead of the test runner.
    #[test]
    fn key_events_through_appkit() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(ON_MAIN_THREAD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{}\n{stderr}", output.status);
        assert!(stderr.contains("key events: ok"), "{stderr}");
    }

    // SAFETY: the system calls the functions in this section on the main thread, after it has
    // loaded the frameworks and before `main`.
    #[used]
    #[unsafe(link_section = "__DATA,__mod_init_func")]
    static BEFORE_MAIN: extern "C" fn() = {
        extern "C" fn before_main() {
            if std::env::var_os(ON_MAIN_THREAD).is_some() {
                // A panic must not leave this function. It has already printed its message.
                let result = std::panic::catch_unwind(check_key_events);
                if result.is_ok() {
                    eprintln!("key events: ok");
                }
                std::process::exit(i32::from(result.is_err()));
            }
        }
        before_main
    };

    /// Option as Alt, with each value of the setting, and changes of it while the app runs.
    fn check_option(controller: &Controller, view: &TerminalView) {
        use crate::config::BoolOrName;
        const LEFT: NSEventModifierFlags = NSEventModifierFlags(0x0008_0020);
        const RIGHT: NSEventModifierFlags = NSEventModifierFlags(0x0008_0040);
        const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
        const CTRL: NSEventModifierFlags = NSEventModifierFlags::Control;
        const B: u16 = 0x0B;

        // What B types on the current layout.
        let typed = |flags| {
            let b = event(NSEventType::KeyDown, flags, "", B);
            b.charactersByApplyingModifiers(flags).unwrap().to_string()
        };
        let plain = typed(NSEventModifierFlags::empty());
        let special = typed(LEFT);
        assert_ne!(plain, special);
        let press = |flags, keycode| {
            let characters = event(NSEventType::KeyDown, flags, "", keycode)
                .charactersByApplyingModifiers(flags)
                .unwrap()
                .to_string();
            view.keyDown(&event(NSEventType::KeyDown, flags, &characters, keycode));
            sent().into_iter().map(|(_, text)| text).collect::<String>()
        };
        let feed = |bytes: &[u8]| {
            controller.feed_surface_output(view.tab(), view.surface(), bytes);
        };
        let configure = |value: Option<BoolOrName>| {
            controller.apply_config(&crate::config::Config {
                keybind: vec!["ctrl+x=text:hi".into(), "alt+n=text:shortcut".into()],
                macos_option_as_alt: value,
                ..Default::default()
            });
        };
        let name = |name: &str| Some(BoolOrName::Name(name.into()));
        feed(b"\x1bc");

        for (value, left, right) in [
            (Some(BoolOrName::Bool(false)), false, false),
            (Some(BoolOrName::Bool(true)), true, true),
            (name("left"), true, false),
            (name("right"), false, true),
        ] {
            configure(value.clone());
            for (flags, is_alt) in [(LEFT, left), (RIGHT, right)] {
                let context = format!("{value:?} {flags:?}");
                let (legacy, kitty) = if is_alt {
                    let key = plain.chars().next().map_or(0, u32::from);
                    (format!("\x1b{plain}"), format!("\x1b[{key};3u"))
                } else {
                    (special.clone(), special.clone())
                };
                assert_eq!(press(flags, B), legacy, "{context}");
                feed(b"\x1b[>1u");
                assert_eq!(press(flags, B), kitty, "{context}");
                feed(b"\x1b[<u");
                // These have no text of their own, so Option is always Alt.
                assert_eq!(press(flags | CTRL, B), "\x1b\x02", "{context}");
                assert_eq!(press(flags, 0x33), "\x1b\x7f", "{context}");
                // A shortcut comes first.
                assert_eq!(press(flags, 0x2D), "shortcut", "{context}");
            }
        }

        // Shift still counts. Option+E, an accent on many layouts, is an ordinary key.
        configure(Some(BoolOrName::Bool(true)));
        assert_eq!(press(LEFT | SHIFT, B), format!("\x1b{}", typed(SHIFT)));
        // The input method ignores this key, and the encoder needs its character. Undo in Emacs.
        let minus = 0x1B;
        assert_eq!(press(CTRL | SHIFT, minus), "\x1f");
        assert_eq!(press(LEFT | CTRL | SHIFT, minus), "\x1b\x1f");
        let e = press(LEFT, 0x0E);
        assert!(e.starts_with('\x1b') && e.len() > 1, "{e:?}");

        // Without the setting, the keyboard layout decides.
        configure(None);
        let layout = crate::view::keyboard_layout_id();
        let is_us = matches!(
            layout.as_deref(),
            Some("com.apple.keylayout.US" | "com.apple.keylayout.USInternational")
        );
        let expected = if is_us {
            format!("\x1b{plain}")
        } else {
            special
        };
        assert_eq!(press(LEFT, B), expected, "{layout:?}");
    }

    /// Real mouse events, to the reports that a program gets.
    fn check_mouse(controller: &Controller, tab: TabId, view: &TerminalView) {
        use NSEventType as T;
        const NONE: NSEventModifierFlags = NSEventModifierFlags::empty();
        const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
        const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;

        let feed = |bytes: &[u8]| controller.feed_surface_output(tab, SurfaceId(1), bytes);
        let with_pane = |f: &dyn Fn(&mut Surface)| {
            let mut state = controller.0.borrow_mut();
            f(state
                .tabs
                .get_mut(&tab)
                .unwrap()
                .surfaces
                .get_mut(&SurfaceId(1))
                .unwrap());
        };
        // A mouse event in the middle of a cell.
        let mouse = |kind: NSEventType, flags, button: u32, (col, row): (f64, f64)| {
            let cell = Cell::new((0.0, 0.0));
            with_pane(&|s| cell.set((f64::from(s.font.cell_width), f64::from(s.font.cell_height))));
            let scale = view.window().unwrap().backingScaleFactor();
            let point = NSPoint::new(
                (col + 0.5) * cell.get().0 / scale,
                (row + 0.5) * cell.get().1 / scale,
            );
            mouse_event(view, kind, flags, button, point)
        };
        let reports = || {
            let all = sent();
            assert!(all.iter().all(|(pane, _)| *pane == 1), "{all:?}");
            all.into_iter()
                .map(|(_, text)| text.replace("\x1b[<", ""))
                .collect::<Vec<_>>()
        };
        let selection = || {
            let text = RefCell::new(None);
            with_pane(&|s| *text.borrow_mut() = s.engine().selection_string());
            text.into_inner()
        };
        with_pane(&|s| s.search_close());

        // Programs that ask for all movement get it, once for each cell.
        feed(b"\x1bcone two\x1b[?1003h\x1b[?1006h");
        view.mouseMoved(&mouse(T::MouseMoved, NONE, 0, (2.0, 1.0)));
        view.mouseMoved(&mouse(T::MouseMoved, NONE, 0, (2.0, 1.0)));
        view.mouseMoved(&mouse(T::MouseMoved, NONE, 0, (3.0, 1.0)));
        assert_eq!(reports(), ["35;3;2M", "35;4;2M"]);

        // Drags with every button, and the buttons on the side of a mouse.
        view.rightMouseDown(&mouse(T::RightMouseDown, NONE, 1, (0.0, 0.0)));
        view.rightMouseDragged(&mouse(T::RightMouseDragged, NONE, 1, (1.0, 0.0)));
        view.rightMouseUp(&mouse(T::RightMouseUp, NONE, 1, (1.0, 0.0)));
        assert_eq!(reports(), ["2;1;1M", "34;2;1M", "2;2;1m"]);
        view.otherMouseDown(&mouse(T::OtherMouseDown, NONE, 2, (0.0, 0.0)));
        view.otherMouseDragged(&mouse(T::OtherMouseDragged, NONE, 2, (1.0, 0.0)));
        view.otherMouseUp(&mouse(T::OtherMouseUp, NONE, 2, (1.0, 0.0)));
        assert_eq!(reports(), ["1;1;1M", "33;2;1M", "1;2;1m"]);
        view.otherMouseDown(&mouse(T::OtherMouseDown, NONE, 3, (0.0, 0.0)));
        view.otherMouseUp(&mouse(T::OtherMouseUp, NONE, 3, (0.0, 0.0)));
        assert_eq!(reports(), ["128;1;1M", "128;1;1m"]);

        // Letting go of one of two buttons.
        view.mouseDown(&mouse(T::LeftMouseDown, NONE, 0, (0.0, 0.0)));
        view.rightMouseDown(&mouse(T::RightMouseDown, NONE, 1, (0.0, 0.0)));
        view.rightMouseUp(&mouse(T::RightMouseUp, NONE, 1, (0.0, 0.0)));
        reports();
        view.mouseDragged(&mouse(T::LeftMouseDragged, NONE, 0, (1.0, 0.0)));
        view.mouseUp(&mouse(T::LeftMouseUp, NONE, 0, (1.0, 0.0)));
        assert_eq!(reports(), ["32;2;1M", "0;2;1m"]);

        // Shift selects text, and the program doesn't hear of it.
        view.mouseDown(&mouse(T::LeftMouseDown, SHIFT, 0, (0.0, 0.0)));
        view.mouseDragged(&mouse(T::LeftMouseDragged, SHIFT, 0, (3.0, 0.0)));
        view.mouseUp(&mouse(T::LeftMouseUp, SHIFT, 0, (3.0, 0.0)));
        assert_eq!(selection().unwrap().trim_end(), "one");
        assert_eq!(reports(), [""; 0]);

        // Neither does Shift with a right click, which opens the menu.
        let right_click = |flags| mouse(T::RightMouseDown, flags, 1, (0.0, 0.0));
        assert!(view.menuForEvent(&right_click(NONE)).is_none());
        assert!(view.menuForEvent(&right_click(SHIFT)).is_some());
        assert_eq!(reports(), [""; 0]);

        // The wheel is reported where the mouse is.
        view.mouseMoved(&mouse(T::MouseMoved, NONE, 0, (5.0, 2.0)));
        reports();
        with_pane(&|s| s.report_wheel(true, Default::default()));
        assert_eq!(reports(), ["64;6;3M"]);

        // A link is under the mouse only with Command, also if that comes after the movement.
        let hovered = || {
            let cell = Cell::new(None);
            with_pane(&|s| cell.set(s.hovered_cell));
            cell.get()
        };
        feed(b"\x1b[?1003l");
        view.mouseMoved(&mouse(T::MouseMoved, NONE, 0, (2.0, 0.0)));
        assert_eq!(hovered(), None);
        view.flagsChanged(&event(T::FlagsChanged, COMMAND, "", 0x37));
        assert_eq!(hovered(), Some((2, 0)));
        view.flagsChanged(&event(T::FlagsChanged, NONE, "", 0x37));
        assert_eq!(hovered(), None);
        view.mouseMoved(&mouse(T::MouseMoved, COMMAND, 0, (3.0, 0.0)));
        assert_eq!(hovered(), Some((3, 0)));
        view.mouseExited(&mouse(T::MouseMoved, COMMAND, 0, (3.0, 0.0)));
        assert_eq!(hovered(), None);
        view.flagsChanged(&event(T::FlagsChanged, COMMAND, "", 0x37));
        assert_eq!(hovered(), None);
        view.flagsChanged(&event(T::FlagsChanged, NONE, "", 0x37));
        sent();
    }

    /// Core Graphics' event, for `msg_send!`.
    #[repr(C)]
    struct CGEvent([u8; 0]);

    // SAFETY: this is how Objective-C describes a pointer to one.
    unsafe impl objc2::RefEncode for CGEvent {
        const ENCODING_REF: objc2::Encoding =
            objc2::Encoding::Pointer(&objc2::Encoding::Struct("__CGEvent", &[]));
    }

    /// A mouse event at `point` in `view`, counted from its top left. `button` is AppKit's number.
    pub(in crate::app) fn mouse_event(
        view: &TerminalView,
        kind: NSEventType,
        flags: NSEventModifierFlags,
        button: u32,
        point: NSPoint,
    ) -> Retained<NSEvent> {
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreateMouseEvent(
                source: *const std::ffi::c_void,
                kind: u32,
                at: NSPoint,
                button: u32,
            ) -> *mut std::ffi::c_void;
            fn CGEventSetFlags(event: *mut std::ffi::c_void, flags: u64);
            fn CFRelease(object: *mut std::ffi::c_void);
        }

        // Without a window, an event's place in the window is its place on the screen, which Core
        // Graphics counts from the top.
        let mut at = view.convertPoint_toView(point, None);
        let screens = objc2_app_kit::NSScreen::screens(view.mtm());
        at.y = screens.objectAtIndex(0).frame().size.height - at.y;
        // SAFETY: these are the documented signatures. The event isn't posted, only made, and
        // `NSEvent` keeps its own reference.
        let event: Option<Retained<NSEvent>> = unsafe {
            let raw = CGEventCreateMouseEvent(std::ptr::null(), kind.0 as u32, at, button);
            CGEventSetFlags(raw, flags.0 as u64);
            let event = msg_send![objc2::class!(NSEvent), eventWithCGEvent: raw.cast::<CGEvent>()];
            CFRelease(raw);
            event
        };
        event.unwrap()
    }

    /// The frame gets the composing text, and the input method the place of the cursor on the
    /// screen. `view` is composing one wide character.
    fn check_composing_text(controller: &Controller, tab: TabId, view: &TerminalView) {
        let state = controller.0.borrow();
        let overlay = state.tabs[&tab].surfaces[&view.surface()].overlay(true, false);
        assert_eq!(overlay.preedit.map(|p| p.width()), Some(2));

        let window = view.window().unwrap();
        let pane = window.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
        for row in [0, 3] {
            view.set_cursor_place(CursorPlace {
                col: 1,
                row,
                cols: 80,
                cell_width: 10.0,
                cell_height: 20.0,
            });
            let range = objc2_foundation::NSRange::new(0, 1);
            let actual = std::ptr::null_mut::<objc2_foundation::NSRange>();
            // SAFETY: this is the method of NSTextInputClient, and the pointer may be null.
            let rect: NSRect =
                unsafe { msg_send![view, firstRectForCharacterRange: range, actualRange: actual] };
            assert_eq!(rect.size, NSSize::new(20.0, 20.0));
            assert_eq!(rect.origin.x, pane.origin.x + 15.0);
            // The screen has its origin at the bottom.
            let top = pane.origin.y + pane.size.height;
            assert_eq!(rect.origin.y + 20.0, top - 20.0 * row as f64);
        }
    }

    fn check_key_events() {
        const NONE: NSEventModifierFlags = NSEventModifierFlags::empty();
        const CTRL: NSEventModifierFlags = NSEventModifierFlags::Control;
        const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
        const OPTION: NSEventModifierFlags = NSEventModifierFlags::Option;
        const DOWN: NSEventType = NSEventType::KeyDown;
        const UP: NSEventType = NSEventType::KeyUp;
        const FLAGS: NSEventType = NSEventType::FlagsChanged;

        let mtm = MainThreadMarker::new().unwrap();
        let config = crate::config::Config {
            keybind: vec!["ctrl+x=text:hi".into()],
            ..Default::default()
        };
        let controller = Controller::new(&config, mtm);
        let (tab, [first, second]) = two_panes(&controller, mtm);
        let only = |text: &str| vec![(1, text.to_string())];
        let feed = |bytes: &[u8]| controller.feed_surface_output(tab, SurfaceId(1), bytes);

        autoreleasepool(|_| {
            // A letter, Enter, Ctrl+C and the keypad's Enter.
            second.keyDown(&event(DOWN, NONE, "a", 0x00));
            assert_eq!(sent(), only("a"));
            second.keyUp(&event(UP, NONE, "a", 0x00));
            assert_eq!(sent(), []);
            second.keyDown(&event(DOWN, NONE, "\r", 0x24));
            assert_eq!(sent(), only("\r"));
            second.keyDown(&event(DOWN, CTRL, "\x03", 0x08));
            assert_eq!(sent(), only("\x03"));
            second.keyDown(&event(DOWN, NONE, "\x03", 0x4C));
            assert_eq!(sent(), only("\r"));

            // What an input method does. AppKit runs a real one only in a window with the focus.
            let none = objc2_foundation::NSRange::new(usize::MAX, 0);
            let mark = |text: &str| {
                let text = NSString::from_str(text);
                // SAFETY: this is the method of NSTextInputClient, with a string.
                let _: () = unsafe {
                    msg_send![&*second, setMarkedText: &*text, selectedRange: none, replacementRange: none]
                };
            };
            mark("\u{3042}");
            check_composing_text(&controller, tab, &second);
            second.keyDown(&event(DOWN, NONE, "\x7f", 0x33));
            assert_eq!(sent(), []);
            mark("");
            second.keyDown(&event(DOWN, NONE, "\x7f", 0x33));
            assert_eq!(sent(), only("\x7f"));
            mark("\u{3042}");
            let text = NSString::from_str("\u{3042}");
            // SAFETY: as above.
            let _: () = unsafe { msg_send![&*second, insertText: &*text, replacementRange: none] };
            assert_eq!(sent(), only("\u{3042}"));

            // Option+Backspace with the Kitty protocol, then every key and its release.
            feed(b"\x1b[>1u");
            second.keyDown(&event(DOWN, OPTION, "\x7f", 0x33));
            assert_eq!(sent(), only("\x1b[127;3u"));
            feed(b"\x1b[>11u");
            second.keyDown(&event(DOWN, NONE, "a", 0x00));
            assert_eq!(sent(), only("\x1b[97u"));
            second.keyUp(&event(UP, NONE, "a", 0x00));
            assert_eq!(sent(), only("\x1b[97;1:3u"));
            second.flagsChanged(&event(FLAGS, SHIFT, "", 0x38));
            assert_eq!(sent(), only("\x1b[57441;2u"));
            second.flagsChanged(&event(FLAGS, NONE, "", 0x38));
            assert_eq!(sent(), only("\x1b[57441;1:3u"));

            // Only a key that goes down clears the bell.
            let bell = |ringing: Option<bool>| {
                let state = controller.0.borrow();
                let bell = &state.tabs[&tab].bell_ringing;
                ringing.map_or_else(|| bell.get(), |ringing| bell.replace(ringing))
            };
            second.keyDown(&event(DOWN, NONE, "a", 0x00));
            assert!(!bell(Some(true)));
            second.keyUp(&event(UP, NONE, "a", 0x00));
            second.flagsChanged(&event(FLAGS, SHIFT, "", 0x38));
            assert!(bell(None));
            second.keyDown(&event(DOWN, NONE, "a", 0x00));
            assert!(!bell(None));
            sent();

            check_option(&controller, &second);

            // A pane without the focus ignores what reaches it.
            controller.feed_surface_output(tab, SurfaceId(0), b"\x1b[>11u");
            first.keyUp(&event(UP, NONE, "a", 0x00));
            first.flagsChanged(&event(FLAGS, SHIFT, "", 0x38));
            assert_eq!(sent(), []);

            // AppKit offers a shortcut to the first pane first.
            let content = second.window().unwrap().contentView().unwrap();
            assert!(content.performKeyEquivalent(&event(DOWN, CTRL, "\x18", 0x07)));
            assert_eq!(sent(), only("hi"));

            // Shift+Left goes to the program, unless there is a selection to change.
            const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;
            feed(b"\x1bcone two");
            let selection = || {
                let state = controller.0.borrow();
                let engine = state.tabs[&tab].surfaces[&SurfaceId(1)].engine();
                engine.selection_string()
            };
            second.keyDown(&event(DOWN, SHIFT, "\u{f702}", 0x7B));
            assert_eq!(sent(), only("\x1b[1;2D"));
            assert!(content.performKeyEquivalent(&event(DOWN, COMMAND, "a", 0x00)));
            assert_eq!(selection().unwrap(), "one two");

            // That fills the selection clipboard, and not the user's. Command+Shift+V and the
            // middle button paste it.
            assert_eq!(crate::clipboard::read(), None);
            let paste = event(DOWN, COMMAND | SHIFT, "v", 0x09);
            assert!(content.performKeyEquivalent(&paste));
            assert_eq!(sent(), only("one two"));
            controller.middle_click(tab, SurfaceId(1));
            assert_eq!(sent(), only("one two"));

            // Several lines need the user's consent, as from the clipboard.
            let board = crate::clipboard::selection_pasteboard();
            crate::clipboard::write_text(&board, "one\ntwo");
            controller.set_paste_confirm_hook(Some(false));
            controller.middle_click(tab, SurfaceId(1));
            assert_eq!(sent(), []);
            controller.set_paste_confirm_hook(None);
            second.keyDown(&event(DOWN, SHIFT, "\u{f702}", 0x7B));
            assert_eq!(selection().unwrap(), "one tw");
            assert_eq!(sent(), []);

            // Command+K clears the screen, and asks a shell to draw its prompt again.
            let clear = || content.performKeyEquivalent(&event(DOWN, COMMAND, "k", 0x28));
            feed(b"\r\nthree");
            assert!(clear());
            assert_eq!(selection(), None);
            assert_eq!(sent(), []);
            feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
            assert!(clear());
            assert_eq!(sent(), only("\x0c"));
            feed(b"\x1b[?1049h");
            assert!(!clear());
            assert_eq!(sent(), []);

            // Command+Shift+Up shows the prompt above, Command+J the selection, and Command+E
            // searches for it.
            let offset =
                || controller.0.borrow().tabs[&tab].surfaces[&SurfaceId(1)].scrollback_offset;
            let command = |flags, characters, keycode| {
                let event = event(DOWN, COMMAND | flags, characters, keycode);
                assert!(content.performKeyEquivalent(&event));
            };
            feed(b"\x1bc\x1b]133;A\x07$ \x1b]133;B\x07cat\r\n\x1b]133;C\x07");
            feed("text\r\n".repeat(200).as_bytes());
            assert_eq!(offset(), 0);
            command(SHIFT, "\u{f700}", 0x7E);
            let top = offset();
            assert!(top > 100);
            controller.0.borrow_mut().copy_on_select = crate::config::CopyOnSelect::Both;
            command(NONE, "a", 0x00);
            assert!(crate::clipboard::read().unwrap().starts_with("$ cat\ntext"));
            command(SHIFT, "\u{f701}", 0x7D);
            assert_eq!(offset(), top, "there is no prompt below");
            command(NONE, "\u{f72b}", 0x77);
            assert_eq!(offset(), 0);
            command(NONE, "j", 0x26);
            assert_eq!(offset(), top);
            {
                let state = controller.0.borrow();
                let mut engine = state.tabs[&tab].surfaces[&SurfaceId(1)].engine();
                assert!(engine.select_screen_points((2, 0), (4, 0), false));
            }
            command(NONE, "e", 0x0E);
            // A tick searches for a few milliseconds, which can be too short on a busy machine.
            let finish_search = || {
                let mut state = controller.0.borrow_mut();
                let tab = state.tabs.get_mut(&tab).unwrap();
                let pane = tab.surfaces.get_mut(&SurfaceId(1)).unwrap();
                while pane.engine().search_step(std::time::Duration::ZERO).running {}
                pane.search_step();
            };
            finish_search();
            let state = controller.0.borrow();
            let pane = &state.tabs[&tab].surfaces[&SurfaceId(1)];
            assert_eq!(pane.search_needle(), "cat");
            assert_eq!(pane.search_match_count(), 1);
            assert_eq!(pane.search_overlay.as_ref().unwrap().needle(), "cat");
            drop(state);

            // The only match becomes the current one. New output adds matches in the next tick, and
            // doesn't scroll.
            let search = || {
                let state = controller.0.borrow();
                let pane = &state.tabs[&tab].surfaces[&SurfaceId(1)];
                (pane.search_match_count(), pane.search_current_index())
            };
            assert_eq!(search(), (1, Some(0)));
            assert_eq!(offset(), top);
            feed(b"cat cat\r\n");
            controller.tick_service();
            finish_search();
            assert_eq!(search(), (3, Some(0)));
            assert_eq!(offset(), top);
            controller.search_navigate_previous(tab, SurfaceId(1));
            assert_eq!(search(), (3, Some(2)));
            assert_eq!(offset(), 0);
            controller.search_set_needle(tab, SurfaceId(1), "nothing");
            assert_eq!(search(), (0, None));

            check_mouse(&controller, tab, &second);
            super::super::menus::tests::check(&controller, tab, &second);
            super::super::tab_strip::tests::check(&controller, tab);

            // Command+Option+W closes the tab with both panes, and Command+Shift+W the window. Both
            // ask first.
            for flags in [OPTION, SHIFT] {
                let (tab, [_, view]) = two_panes(&controller, mtm);
                let content = view.window().unwrap().contentView().unwrap();
                let close = |answer| {
                    controller.set_close_confirm_hook(Some(answer));
                    let event = event(DOWN, COMMAND | flags, "w", 0x0D);
                    assert!(content.performKeyEquivalent(&event));
                    !controller.0.borrow().tabs.contains_key(&tab)
                };
                assert!(!close(false));
                assert!(close(true));
            }
            assert_eq!(controller.0.borrow().tabs.len(), 1);
        });
        // The controller and its views refer to each other, and the process ends here.
        std::mem::forget(controller);
    }
}
