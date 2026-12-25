//! Native tabs and splits for `tmux -CC` sessions, and what is sent back to tmux.

use super::*;

/// Where a display-only tmux pane surface sources its `Terminal` from (ADR 006
/// slice 5b-native, Option (a): the Viewer stays the single owner/feeder of pane
/// bytes; the pane surface renders it by reference).
///
/// The surface's own [`SurfaceId`] (its key in the tab's surface map, minted by
/// the [`Reconciler`](crate::tmux_reconcile::Reconciler)) is what
/// [`TmuxSession::pane_terminal`](crate::tmux_session::TmuxSession::pane_terminal)
/// resolves back to the pane `Terminal`, so this only needs to locate the
/// control surface that owns the session.
#[derive(Debug, Clone, Copy)]
pub(super) struct DisplaySource {
    /// The tab holding the control surface running `tmux -CC`.
    pub(super) control_tab: TabId,
    /// The control surface (within `control_tab`) whose `TmuxSession` owns this
    /// pane's `Terminal`.
    pub(super) control_surface: SurfaceId,
}

/// What [`Surface::pump_tmux`] leaves for the controller to apply.
#[derive(Default)]
pub(super) struct TmuxPump {
    pub(super) plan: Option<crate::tmux_reconcile::ReconcilePlan>,
    /// tmux left control mode.
    pub(super) exit: bool,
    pub(super) focus: Option<SurfaceId>,
    /// What programs in panes asked of the clipboard, and the panes' surfaces.
    pub(super) clipboard: Vec<(SurfaceId, ClipboardRequest)>,
}

/// One tmux control-mode reconcile event, collected during the per-surface
/// pump loop and applied to native tabs after that borrow drops (ADR 006 slice
/// 5b-native). `plan` is the native tab/split intent; `exit` tears the session's
/// tabs down.
pub(super) struct TmuxReconcileEvent {
    pub(super) tab: TabId,
    pub(super) surface: SurfaceId,
    pub(super) plan: Option<crate::tmux_reconcile::ReconcilePlan>,
    pub(super) exit: bool,
    /// A tmux-initiated active-pane change: the surface to move keyboard focus to
    /// after the plan is applied (ADR 006 slice 5e — tmux→app focus sync).
    pub(super) focus: Option<SurfaceId>,
}

/// A native window action on a tmux-managed tab, redirected to its tmux
/// control-command equivalent (ADR 006 slice 5e). The Viewer owns the tab's
/// layout, so the native handler enqueues one of these through the control
/// session instead of mutating the native `SplitTree`; the effect returns as a
/// `%layout-change` / `%window-*` reconcile.
pub(super) enum TmuxNativeAction {
    /// A split (`split-window`): `horizontal` picks a left/right (`-h`) vs
    /// top/bottom (`-v`) split, `before` (`-b`) places the new pane first.
    Split { horizontal: bool, before: bool },
    /// A new tab while focus is in a tmux window → `new-window` (iTerm2-style).
    NewWindow,
    /// A pane close (`kill-pane`).
    KillPane,
    /// A focus change onto a tmux pane → `select-pane` (make it tmux-active so
    /// bare `split-window` / the active-pane indicator target it).
    SelectPane,
}

impl Surface {
    /// Drive the tmux control-mode lifecycle for this surface from the drained
    /// notification batch (ADR 006 slice 5c). Constructs the [`TmuxSession`] on
    /// the first `Enter`, feeds the batch, writes the session's outgoing
    /// command bytes back to this surface's own pty (control mode is in-band on
    /// the same pty), tears the session down on `Exit`, and returns the native
    /// reconcile plan + exit flag for the controller to apply after the
    /// per-surface borrow drops. Returns an empty result for an ordinary
    /// (non-tmux) pane, which drains an empty notification vec.
    pub(super) fn pump_tmux(
        &mut self,
        notifications: Vec<qwertty_term_vt::tmux::Notification>,
    ) -> TmuxPump {
        use qwertty_term_vt::tmux::Notification;

        if notifications.is_empty() {
            return TmuxPump::default();
        }
        // Lazily start a session on the first `Enter` (the only notification
        // emitted before a session exists). A stray notification with no session
        // and no `Enter` is ignored — nothing to drive.
        if self.tmux.is_none()
            && notifications
                .iter()
                .any(|n| matches!(n, Notification::Enter))
        {
            let mut session = crate::tmux_session::TmuxSession::new(self.startup_colors.clone());
            // Declare this control client's grid before the session starts up, so
            // tmux lays windows/panes out at the size the UI actually draws at.
            // A control client's size comes from `refresh-client -C`, not the pty
            // winsize — without this tmux uses the *session's* size and every pane
            // terminal ends up sized to a grid we never draw at (garbled panes).
            // The Viewer folds it into its startup sequence, ahead of the first
            // `list-windows`, so the very first layout is already correct.
            let _ = session.set_client_size(self.cols, self.rows);
            session.set_cell_size(self.font.cell_width, self.font.cell_height);
            self.tmux = Some(session);
            // Control mode is live on this surface: stop painting its grid. tmux's
            // `tmux%` prompt and any stray non-DCS `%…` bytes would otherwise paint
            // this (soon-hidden) control surface's real grid and flash into view
            // whenever it is momentarily shown (ADR 006 gap 5 — exit-flash).
            // Cleared on `%exit` below so the underlying shell repaints.
            //
            // Do NOT write an erase sequence here: control-mode output is one long
            // DCS passthrough (`\eP1000p …`) that stays open for the whole session,
            // and injecting an `ESC`-based CSI from this (main) thread would
            // terminate that live DCS mid-stream — the parser unhooks, emits a
            // spurious tmux `Exit`, and every following `%output` prints as raw
            // text. Suppression alone (below) prevents the flash without touching
            // the byte stream.
            self.engine().set_tmux_suppress_print(true);
        }
        let Some(update) = self.tmux.as_mut().map(|s| s.ingest(notifications)) else {
            return TmuxPump::default();
        };
        // Write each command block back to the control pty (already newline-
        // terminated). This is the in-band request half of control mode.
        //
        // Not when this batch ended the session: control mode is in-band, so once
        // tmux is gone the pty belongs to whatever launched it — usually the
        // user's shell. Any command still queued (a `%window-close` queues a
        // `list-windows` refresh, for instance) would then be *typed into their
        // shell*, which is where the stray `sh: list-windows: command not found`
        // after closing the last tmux tab came from.
        if !update.exit {
            for command in &update.commands {
                self.send_pty(command);
            }
        }
        let focus = update.focus;
        let session = self.tmux.as_mut();
        let clipboard = session.map_or_else(Vec::new, |s| s.take_clipboard_requests());
        // On exit (or a defunct session) drop it so a later re-entry starts
        // fresh; the controller tears the native tabs down from `tmux_exit`.
        if update.exit || self.tmux.as_ref().is_some_and(|s| s.is_defunct()) {
            self.tmux = None;
            // Control mode ended: resume normal grid painting so the underlying
            // shell (which regains this pty as `tmux -CC` exits) repaints.
            self.engine().set_tmux_suppress_print(false);
        }
        TmuxPump {
            plan: update.plan,
            exit: update.exit,
            focus,
            clipboard,
        }
    }

    /// Read access to this surface's live tmux control-mode session, if it is
    /// running `tmux -CC`. The native tab layer reads pane terminals out of it
    /// for rendering (ADR 006 slice 5b-native).
    pub(super) fn tmux_session(&self) -> Option<&crate::tmux_session::TmuxSession> {
        self.tmux.as_ref()
    }
}

/// The session that a tmux pane belongs to.
pub(super) fn tmux_session_of(
    tabs: &HashMap<TabId, Tab>,
    pane: DisplaySource,
) -> Option<&crate::tmux_session::TmuxSession> {
    let control = tabs.get(&pane.control_tab)?;
    control.surfaces.get(&pane.control_surface)?.tmux_session()
}

impl Controller {
    // -- tmux control mode ------------------------------------------------

    /// Apply the tmux control-mode reconcile events collected during a tick's
    /// per-surface pump (ADR 006 slice 5b-native). Called with **no** controller
    /// borrow held, so it is free to create/remove native tabs.
    ///
    /// Each event carries the control surface `(tab, surface)` running `tmux -CC`
    /// and either a [`ReconcilePlan`](crate::tmux_reconcile::ReconcilePlan) (the
    /// window/pane tree changed) or an `exit` flag (control mode ended). The plan
    /// is applied as Option (a): each tmux **window** becomes a native **tab**
    /// grouped with the control surface's window, and each tmux **pane** becomes
    /// a **display-only split surface** in that tab (rendered from the Viewer's
    /// pane `Terminal` in [`render_tmux_panes`](Self::render_tmux_panes)).
    ///
    /// The native tab creation is driven off `SetSplitTree` (create-or-update)
    /// rather than `CreateTab`: the Reconciler emits a `SetSplitTree` for *every*
    /// present window on each reconcile, and it carries the tree we need to build
    /// the panes, so [`tmux_tabs`](ControllerState::tmux_tabs) membership is the
    /// single source of truth for whether a native tab already exists. `RemoveTab`
    /// closes gone windows; `CreateTab` is implied by the first `SetSplitTree`.
    pub(super) fn apply_tmux_reconciles(&self, events: Vec<TmuxReconcileEvent>) {
        for event in events {
            let key = (event.tab, event.surface);
            if event.exit {
                // Control mode ended. I1 (never-empty window): restore the
                // hidden `tmux -CC` control tab **before** tearing down the
                // tmux-window tabs, so the window group never passes through a
                // zero-visible-surface state (a zero-surface window self-closes,
                // which is the "close last pane closed the window" bug). Only
                // then close every native tab mirroring this control session.
                tmux_trace!("session EXIT -> tearing down ALL tabs for this control");
                self.restore_control_tab(event.tab);
                let tabs: Vec<TabId> = self
                    .0
                    .borrow_mut()
                    .tmux_tabs
                    .remove(&key)
                    .map(|m| m.into_values().collect())
                    .unwrap_or_default();
                for tab in tabs {
                    self.close_tab(tab);
                }
                continue;
            }
            let control = DisplaySource {
                control_tab: event.tab,
                control_surface: event.surface,
            };
            if let Some(plan) = event.plan {
                self.apply_tmux_plan(key, control, &plan);
            }
            // tmux moved its active pane (e.g. a fresh split makes its new pane
            // active): mirror that into the app's keyboard focus, after any plan
            // above has created the pane's surface. This is the tmux→app half of
            // focus sync; it does NOT send `select-pane` back (no echo loop).
            if let Some(surface) = event.focus {
                self.apply_tmux_focus(surface);
            }
        }
        // With tracing on, dump the whole observable picture after every
        // reconcile: which tabs exist, whether each mirrors a tmux window, which
        // are on screen, and what each pane actually shows. That is what turns a
        // hands-on repro into a diagnosable log.
        if tmux_trace_enabled() {
            self.dump_tmux_state("after reconcile");
        }
    }

    /// Apply one tmux reconcile plan's tab create/remove/set-tree ops to the
    /// native tabs for control session `key` (ADR 006 slice 5b-native), then hide
    /// the raw control tab once at least one tmux-window tab exists. Split out of
    /// [`apply_tmux_reconciles`](Self::apply_tmux_reconciles) so a focus-only
    /// event (no plan) still reaches the focus-application step.
    fn apply_tmux_plan(
        &self,
        key: (TabId, SurfaceId),
        control: DisplaySource,
        plan: &crate::tmux_reconcile::ReconcilePlan,
    ) {
        tmux_trace!(
            "plan ops={:?} map={:?}",
            plan.ops.len(),
            self.0.borrow().tmux_tabs.get(&key).map(|m| {
                let mut v: Vec<_> = m.iter().map(|(w, t)| (*w, t.0)).collect();
                v.sort();
                v
            })
        );
        // 1. Remove native tabs for windows that disappeared.
        for op in &plan.ops {
            if let crate::tmux_reconcile::ReconcileOp::RemoveTab { window_id } = op {
                tmux_trace!("RemoveTab window={window_id}");
                let native = self
                    .0
                    .borrow_mut()
                    .tmux_tabs
                    .get_mut(&key)
                    .and_then(|m| m.remove(window_id));
                if let Some(tab) = native {
                    self.close_tab(tab);
                }
            }
        }
        // 2. Create-or-update a native tab for every present window.
        for op in &plan.ops {
            if let crate::tmux_reconcile::ReconcileOp::SetSplitTree { window_id, tree } = op {
                let existing = self
                    .0
                    .borrow()
                    .tmux_tabs
                    .get(&key)
                    .and_then(|m| m.get(window_id))
                    .copied();
                match existing {
                    Some(tab) => self.update_tmux_tab(tab, control, tree),
                    None => {
                        // `spawn_tmux_tab` registers the tab itself, before the
                        // window goes live, so it can never be interactable while
                        // unregistered.
                        self.spawn_tmux_tab(key, *window_id, control, tree);
                    }
                }
            }
        }
        // Control-surface visibility follows I1 + I4: while ≥1 tmux-window tab
        // exists, hide the raw `tmux -CC` control tab so the user sees only the
        // tmux windows (I4, upstream behaviour). But the moment a reconcile
        // removes the *last* tmux-window tab (e.g. the last window was killed),
        // restore the control tab so the window group never sits at zero visible
        // surfaces (I1 — never-empty window). `restore_control_tab` is a no-op if
        // the control tab was never hidden (the pre-first-window case), and
        // `hide_control_tab` is a no-op once already hidden.
        // `Some(true)` ≥1 tmux window → hide the control tab (I4). `Some(false)`
        // the map entry exists but is empty → the session had windows and the
        // user just closed the last one: restore the control tab (I1) *and*
        // detach the `tmux -CC` client so it exits instead of lingering (with
        // `detach-on-destroy off` tmux keeps the client attached otherwise —
        // the "closing both tabs doesn't kill tmux -CC" orphan). `None` no entry
        // → pre-first-window startup: restore only, nothing to detach.
        let map_populated = self.0.borrow().tmux_tabs.get(&key).map(|m| !m.is_empty());
        match map_populated {
            Some(true) => self.hide_control_tab(control.control_tab),
            Some(false) => {
                tmux_trace!("map empty -> restore control tab + detach-client");
                self.restore_control_tab(control.control_tab);
                self.detach_tmux_control(control);
            }
            None => self.restore_control_tab(control.control_tab),
        }
    }

    /// Move the app's keyboard focus to the tmux pane `surface` (ADR 006 slice
    /// 5e — the tmux→app half of focus sync). Finds the native tmux-window tab
    /// holding that display-only surface, focuses it in the tree, sends per-pane
    /// focus reporting, and makes its view the window's first responder — WITHOUT
    /// sending a `select-pane` back to tmux (this focus *originated* from tmux,
    /// so echoing it would be redundant control traffic). No-op if the surface is
    /// not a live display pane.
    fn apply_tmux_focus(&self, surface: SurfaceId) {
        let view = {
            let mut state = self.0.borrow_mut();
            // Find the tab whose surface map holds this (unique) display surface.
            let Some((&tab_id, _)) = state
                .tabs
                .iter()
                .find(|(_, t)| t.surfaces.contains_key(&surface))
            else {
                return;
            };
            let Some(t) = state.tabs.get_mut(&tab_id) else {
                return;
            };
            let previous = t.tree.focused();
            if previous == surface {
                return; // already focused; nothing to do.
            }
            if !t.tree.focus(surface) {
                return;
            }
            if let Some(prev) = t.surfaces.get_mut(&previous) {
                prev.set_focus(false);
            }
            if let Some(next) = t.surfaces.get_mut(&surface) {
                next.set_focus(true);
            }
            t.surfaces.get(&surface).map(|s| s.view.clone())
        };
        if let Some(view) = view
            && let Some(window) = view.window()
        {
            window.makeFirstResponder(Some(&view));
        }
    }

    /// Hide the `tmux -CC` control surface's window while its control-mode
    /// session is live (ADR 006 slice 5d polish). The window is ordered out (its
    /// native tab disappears from the group) but the surface keeps being pumped,
    /// so the in-band control protocol continues. Idempotent — tracked in
    /// [`ControllerState::tmux_hidden_controls`].
    fn hide_control_tab(&self, control_tab: TabId) {
        let window = {
            let mut state = self.0.borrow_mut();
            // `tmux_hidden_controls` records our *intent* to keep this control
            // tab hidden; it is NOT a reliable statement about the window. When a
            // tabbed window closes, AppKit surfaces a sibling tab — and the
            // control window is a member of that tab group, so closing a tmux tab
            // can put the raw `tmux -CC` surface back on screen behind our backs.
            // Previously this early-returned on "already hidden" and so never
            // re-hid it: the user was left staring at the control surface (whose
            // grid painting is suppressed, so it shows stale text and no prompt)
            // while the surviving tmux tab was fine underneath. Always re-assert.
            state.tmux_hidden_controls.insert(control_tab);
            state.tabs.get(&control_tab).map(|t| t.window.clone())
        };
        if let Some(window) = window {
            // Only act when it is really on screen, so the common case stays a
            // cheap visibility check with no orderOut/render-clock churn.
            if !window.isVisible() {
                return;
            }
            window.orderOut(None);
            // The render display link was bound to this window's view; a link
            // pauses for an occluded view, so re-point it at a visible window
            // (the tmux tab) or the render loop stalls.
            self.rebind_render_clock();
        }
    }

    /// Restore a previously [hidden](Self::hide_control_tab) control tab's window
    /// on control-mode exit. No-op if it was never hidden.
    fn restore_control_tab(&self, control_tab: TabId) {
        let window = {
            let mut state = self.0.borrow_mut();
            if !state.tmux_hidden_controls.remove(&control_tab) {
                return; // was not hidden
            }
            state.tabs.get(&control_tab).map(|t| t.window.clone())
        };
        if let Some(window) = window {
            // The control surface's grid painting is suppressed while control mode
            // is live (so the raw `%…` protocol never flashes into view). We are
            // about to put it back in front of the user, so it must be able to
            // draw again — otherwise they get a window that renders nothing as
            // they type: "back to tmux -CC with no control".
            {
                let state = self.0.borrow();
                if let Some(t) = state.tabs.get(&control_tab) {
                    for surface in t.surfaces.values() {
                        surface.engine().set_tmux_suppress_print(false);
                    }
                }
            }
            window.makeKeyAndOrderFront(None);
            self.rebind_render_clock();
        }
    }

    /// Spawn a native tab that mirrors one tmux window (ADR 006 slice 5b-native):
    /// a window whose content is a [`SplitContainer`] holding one display-only
    /// [`Surface`] per pane in `tree`, grouped as a native tab of the control
    /// surface's window. Returns the new [`TabId`], or `None` if no pane surface
    /// could be built (e.g. no font). The panes are drawn from the Viewer's pane
    /// terminals by [`render_tmux_panes`](Self::render_tmux_panes).
    fn spawn_tmux_tab(
        &self,
        key: (TabId, SurfaceId),
        window_id: usize,
        control: DisplaySource,
        tree: &SplitTree,
    ) -> Option<TabId> {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let scale = 2.0; // provisional; corrected from the real window below.

        let id = self.0.borrow_mut().registry.add();
        let leaves = tree.surfaces();

        // Build a display-only surface per pane (each borrows config internally,
        // so build outside any state borrow).
        let container = crate::splitview::SplitContainer::new(
            mtm,
            controller_ptr,
            id,
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(INITIAL_WIDTH, INITIAL_HEIGHT),
            ),
        );
        let mut surfaces: HashMap<SurfaceId, Surface> = HashMap::new();
        let mut default_bg = (0x18u8, 0x18u8, 0x18u8);
        for leaf in &leaves {
            let Some(surface) = self.build_display_surface(mtm, id, *leaf, scale, control) else {
                continue;
            };
            default_bg = surface.default_bg;
            container.addSubview(&surface.view);
            surfaces.insert(*leaf, surface);
        }
        if surfaces.is_empty() {
            // Nothing to show; roll back the registry entry.
            self.0.borrow_mut().registry.remove(id);
            return None;
        }

        let tabbing_mode = match self.0.borrow().window_show_tab_bar {
            crate::config::WindowShowTabBar::Auto => NSWindowTabbingMode::Automatic,
            crate::config::WindowShowTabBar::Always => NSWindowTabbingMode::Preferred,
            crate::config::WindowShowTabBar::Never => NSWindowTabbingMode::Disallowed,
        };
        let titlebar_style = self.0.borrow().macos_titlebar_style;
        let window = make_window(mtm, &container, tabbing_mode, titlebar_style);
        set_window_background(&window, default_bg);
        let strip = (titlebar_style == crate::config::MacTitlebarStyle::Tabs)
            .then(|| TabStrip::install(&window, &container, self.clone(), id, default_bg));
        let window_delegate = WindowDelegate::new(mtm, self.clone(), id);
        window.setDelegate(Some(ProtocolObject::from_ref(&*window_delegate)));

        // Correct the scale from the real window and rebuild fonts if it differs.
        let real_scale = window.backingScaleFactor();
        if (real_scale - scale).abs() > f64::EPSILON {
            let family = self.0.borrow().font_family.clone();
            for surface in surfaces.values_mut() {
                surface.scale = real_scale;
                surface.rebuild_font(family.as_deref());
            }
        }

        let next_surface = leaves.iter().map(|s| s.0).max().map(|m| m + 1).unwrap_or(0);
        let mut tab = Tab {
            tree: tree.clone(),
            surfaces,
            window: window.clone(),
            container: container.clone(),
            strip,
            dividers: Vec::new(),
            _window_delegate: window_delegate,
            next_surface,
            created: std::time::Instant::now(),
            last_title: RefCell::new(String::new()),
            last_subtitle: RefCell::new(String::new()),
            bell_ringing: Cell::new(false),
            resize_overlay: RefCell::new(None),
            resize_overlay_deadline: Cell::new(None),
        };
        tab.relayout(controller_ptr, id, mtm);
        self.0.borrow_mut().tabs.insert(id, tab);
        // Register the tab as tmux-managed BEFORE it becomes live/key below.
        // Every close path (`window_should_close`, `close_tab_confirmed`) decides
        // "is this a tmux window tab?" by looking here; if the window can take a
        // Cmd-W while still unregistered, the close falls through to the ordinary
        // close-window path — which shows the wrong dialog and can tear down the
        // whole session instead of closing one tab.
        self.0
            .borrow_mut()
            .tmux_tabs
            .entry(key)
            .or_default()
            .insert(window_id, id);

        // Group the new tmux-window tab into the control surface's window group
        // so it appears as a native tab (unless tabbing is disallowed).
        if tabbing_mode != NSWindowTabbingMode::Disallowed {
            let parent_window = self
                .0
                .borrow()
                .tabs
                .get(&control.control_tab)
                .map(|t| t.window.clone());
            if let Some(pw) = parent_window {
                add_tab(&pw, &window, NSWindowOrderingMode::Above);
            }
        }

        self.refresh_tab_strips();
        show_window(&window);
        Some(id)
    }

    /// Re-apply a tmux window's split tree to its existing native tab (ADR 006
    /// slice 5b-native): add display-only surfaces for newly-appeared panes,
    /// drop surfaces for panes that vanished, set the tab's tree, and re-lay-out.
    /// Surviving panes keep their surface (the Reconciler keeps a stable
    /// `pane_id → SurfaceId` map), so their content/render state is preserved.
    fn update_tmux_tab(&self, tab_id: TabId, control: DisplaySource, tree: &SplitTree) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let leaves = tree.surfaces();

        // Diff the leaf set against the tab's current surfaces under a scoped
        // borrow: collect the pane ids to add and the surfaces to drop.
        let (to_add, scale, focus_removed): (Vec<SurfaceId>, f64, bool) = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab_id) else {
                return;
            };
            let scale = t.window.backingScaleFactor();
            let present: std::collections::HashSet<SurfaceId> =
                t.surfaces.keys().copied().collect();
            let wanted: std::collections::HashSet<SurfaceId> = leaves.iter().copied().collect();
            // Whether the pane that currently holds focus (and thus, for a fronted
            // tmux tab, the window's first responder) is being removed. If so we
            // must hand focus to a survivor below, or the window is left with a
            // dangling first responder and *no pane accepts keyboard* after a pane
            // close (ADR 006 slice 5e teardown fix).
            let focus_removed = !wanted.contains(&t.tree.focused());
            // Remove panes no longer in the layout.
            for gone in present.difference(&wanted) {
                if let Some(dead) = t.surfaces.remove(gone) {
                    dead.view.removeFromSuperview();
                }
            }
            let to_add: Vec<SurfaceId> = wanted.difference(&present).copied().collect();
            (to_add, scale, focus_removed)
        };

        // Build new display surfaces outside the borrow (config reads borrow).
        let mut built: Vec<(SurfaceId, Surface)> = Vec::new();
        for leaf in to_add {
            if let Some(surface) = self.build_display_surface(mtm, tab_id, leaf, scale, control) {
                built.push((leaf, surface));
            }
        }

        // Insert the new surfaces, set the tree, and re-lay-out under a borrow.
        // If the focused pane was removed, hand focus to the new tree's focused
        // survivor (the reconciler's leftmost leaf) and capture its view so it can
        // be made first responder once the borrow drops.
        let refocus_view: Option<Retained<TerminalView>> = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab_id) else {
                return;
            };
            for (leaf, surface) in built {
                t.container.addSubview(&surface.view);
                t.surfaces.insert(leaf, surface);
            }
            t.tree = tree.clone();
            t.relayout(controller_ptr, tab_id, mtm);
            if focus_removed {
                let survivor = t.tree.focused();
                if let Some(next) = t.surfaces.get_mut(&survivor) {
                    // Focus-IN reporting (mode-1004 + password poll) for the pane
                    // that inherits focus, mirroring the split/close paths.
                    next.set_focus(true);
                    Some(next.view.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };

        // Make the survivor the window's first responder with no borrow held, so
        // keyboard input routes to a live tmux pane after a pane close.
        if let Some(view) = refocus_view
            && let Some(window) = view.window()
        {
            window.makeFirstResponder(Some(&view));
        }
    }

    /// Draw every display-only tmux pane surface from the pane `Terminal` its
    /// control session's Viewer owns (ADR 006 slice 5b-native). Two-phase to
    /// respect the borrow checker: phase 1 reads each display surface's control
    /// session and snapshots its pane terminal into an owned
    /// [`SnapshotWindow`](qwertty_term_vt::snapshot::SnapshotWindow) (immutable
    /// borrow of `state.tabs`, reading one tab's session while identifying
    /// another tab's display surface); phase 2 draws each snapshot through its
    /// own surface's render engine (mutable borrow). Called every render tick —
    /// `%output` updates pane terminals continuously, without a tree change.
    pub(super) fn render_tmux_panes(&self) {
        struct PaneFrame {
            tab: TabId,
            surface: SurfaceId,
            window: qwertty_term_vt::snapshot::SnapshotWindow,
            range: Option<crate::selection::ScreenRange>,
            revision: Revision,
            overlay: Overlay,
            redraw: Redraw,
        }

        // Phase 0: find the panes whose program holds back its output. Give the
        // others their cell size, and move their animations on.
        let mut ready = HashMap::new();
        {
            let mut state = self.0.borrow_mut();
            let panes: Vec<_> = state
                .tabs
                .iter()
                .flat_map(|(tid, tab)| tab.surfaces.iter().map(|(sid, s)| (*tid, *sid, s)))
                .filter_map(|(tid, sid, s)| {
                    let cell = (s.font.cell_width, s.font.cell_height);
                    Some((tid, sid, s.display_source()?, cell))
                })
                .collect();
            let now = std::time::Instant::now();
            for (tid, sid, src, cell) in panes {
                let Some(pane) = state
                    .tabs
                    .get_mut(&tid)
                    .and_then(|tab| tab.surfaces.get_mut(&sid))
                else {
                    continue;
                };
                let mut hold = std::mem::take(&mut pane.sync_hold);
                let revision = state
                    .tabs
                    .get_mut(&src.control_tab)
                    .and_then(|tab| tab.surfaces.get_mut(&src.control_surface))
                    .and_then(|control| control.tmux.as_mut())
                    .and_then(|session| session.prepare_pane(sid, cell, &mut hold, now));
                if let Some(pane) = state
                    .tabs
                    .get_mut(&tid)
                    .and_then(|tab| tab.surfaces.get_mut(&sid))
                {
                    pane.sync_hold = hold;
                }
                if let Some(revision) = revision {
                    ready.insert((tid, sid), revision);
                }
            }
        }

        // Phase 1: snapshot each display pane's foreign terminal (immutable).
        let frames: Vec<PaneFrame> =
            {
                let state = self.0.borrow();
                let mut frames = Vec::new();
                for (tid, tab) in &state.tabs {
                    let is_split = tab.tree.len() > 1;
                    let focused = tab.tree.focused();
                    let window_on_screen = on_screen(&tab.window);
                    for (sid, surface) in &tab.surfaces {
                        let Some(src) = surface.display_source() else {
                            continue; // an ordinary pane; already drawn in the tick loop.
                        };
                        let visible = window_on_screen && !surface.view.isHidden();
                        if !(visible || surface.capture_present) {
                            continue;
                        }
                        let Some(mut revision) = ready.get(&(*tid, *sid)).copied() else {
                            continue;
                        };
                        // Resolve the control surface's live session and this pane's
                        // Viewer-owned terminal, then snapshot it (non-mutating).
                        // Snapshot at this pane's own scrollback offset so wheel
                        // scrolling into the pane's history is honored (the offset
                        // is advanced by `apply_wheel` against the pane terminal's
                        // real scrollback length — the surface's own engine is
                        // empty). Live view is offset 0.
                        let session = state
                            .tabs
                            .get(&src.control_tab)
                            .and_then(|ct| ct.surfaces.get(&src.control_surface))
                            .and_then(|cs| cs.tmux_session());
                        if let Some(session) = session
                            && let Some(term) = session.pane_terminal(*sid)
                        {
                            // Any output in the session draws all of its visible
                            // panes. The pane's own engine is empty, but a change of
                            // its size or font counts too.
                            revision.changes += surface.engine().revision();
                            let overlay = surface.overlay(*sid == focused, is_split);
                            let redraw = surface.redraw(revision, &overlay);
                            if redraw == Redraw::No {
                                continue;
                            }
                            let window = term.snapshot_window(surface.scrollback_offset);
                            // Selection tint (ADR 006 slice 5d): the pane terminal
                            // owns any selection built by `tmux_pane_mouse`; convert
                            // its pin-free screen rect for the tint pass.
                            let range = term.selection_screen_rect().map(
                                |(tlx, tly, brx, bry, rectangle)| crate::selection::ScreenRange {
                                    top_left: (tlx, tly),
                                    bottom_right: (brx, bry),
                                    rectangle,
                                },
                            );
                            frames.push(PaneFrame {
                                tab: *tid,
                                surface: *sid,
                                window,
                                range,
                                revision,
                                overlay,
                                redraw,
                            });
                        }
                    }
                }
                frames
            };

        // One-shot diagnostic: confirm this path (which draws tmux panes from
        // the Viewer's terminals) actually runs on the live render loop. Fires
        // the first time >=1 pane is drawn. If you see this line, the display
        // link is rendering tmux panes; if the panes are still blank after it,
        // the problem is downstream (snapshot/draw), not the missing call.
        if !frames.is_empty() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "qwertty-term[tmux]: rendering {} pane(s) from viewer terminals",
                    frames.len()
                );
            }
        }

        // Phase 2: draw each snapshot through its own surface (mutable).
        let mut state = self.0.borrow_mut();
        for f in frames {
            if let Some(tab) = state.tabs.get_mut(&f.tab)
                && let Some(surface) = tab.surfaces.get_mut(&f.surface)
            {
                let matches = Default::default();
                surface.render_window(f.window, f.range, matches, f.revision, f.overlay, f.redraw);
            }
        }
    }

    /// Resize the `tmux -CC` control surface's pty to match the current window
    /// size for a tmux-window tab, so tmux re-lays-out its panes to the new
    /// client dimensions (ADR 006 — native→tmux resize). No-op for an ordinary
    /// tab or when the size is unchanged (the unchanged guard also prevents a
    /// resize↔`%layout-change` feedback loop).
    pub(super) fn propagate_tmux_window_resize(&self, tab: TabId) {
        // Compute the target control-client grid + locate the control surface.
        let Some((control, cols, rows, cw, ch)) = (|| {
            let state = self.0.borrow();
            let t = state.tabs.get(&tab)?;
            // A tmux-window tab's surfaces are all display panes; grab one's
            // control source. `None` for an ordinary tab.
            let src = t.surfaces.values().find_map(|s| s.display_source())?;
            let surface = t.surfaces.values().next()?;
            let (cw, ch) = (surface.font.cell_width, surface.font.cell_height);
            let scale = t.window.backingScaleFactor();
            let bounds = t.container.bounds();
            let (w, h) = (
                (bounds.size.width * scale) as usize,
                (bounds.size.height * scale) as usize,
            );
            let (cols, rows) = crate::geometry::grid_size(w, h, cw, ch);
            Some((src, cols, rows, cw, ch))
        })() else {
            return;
        };
        let mut state = self.0.borrow_mut();
        if let Some(cs) = state
            .tabs
            .get_mut(&control.control_tab)
            .and_then(|t| t.surfaces.get_mut(&control.control_surface))
        {
            // Keep the control surface's own engine + pty in step.
            if cs.cols != cols || cs.rows != rows {
                cs.cols = cols;
                cs.rows = rows;
                cs.engine().resize(cols, rows);
                if let Some(io) = &cs.io {
                    io.resize(cols as u16, rows as u16, cw, ch);
                }
            }
            // Declare the new grid to tmux. This is the load-bearing half: a
            // control client's size comes from `refresh-client -C`, not the pty
            // winsize, so this is what makes tmux re-lay-out to the window. The
            // Viewer dedups repeats, so a steady window sends nothing.
            let cmds = cs
                .tmux
                .as_mut()
                .map(|sess| sess.set_client_size(cols, rows))
                .unwrap_or_default();
            for cmd in &cmds {
                cs.send_pty(cmd);
            }
        }
    }

    /// Deliver already-encoded key bytes for a display-only tmux pane surface to
    /// its tmux session (ADR 006 slice 5d). The pane has no pty; the control
    /// surface's [`TmuxSession`] turns the bytes into a `send-keys` control
    /// command, which is written to the control pty (control mode is in-band).
    /// `pane_surface` is the display-only surface's own id (the Reconciler's
    /// stable pane→surface key). No-op if the control surface/session is gone.
    pub(super) fn route_keys_to_tmux(
        &self,
        state: &mut ControllerState,
        src: DisplaySource,
        pane_surface: SurfaceId,
        bytes: &[u8],
    ) {
        if let Some(cs) = state
            .tabs
            .get_mut(&src.control_tab)
            .and_then(|t| t.surfaces.get_mut(&src.control_surface))
        {
            let commands = cs
                .tmux
                .as_mut()
                .map(|sess| sess.send_keys(pane_surface, bytes))
                .unwrap_or_default();
            for cmd in &commands {
                cs.send_pty(cmd);
            }
        }
    }

    /// The display source of `surface` in `tab`, if it is a display-only tmux
    /// pane surface — i.e. `tab` is a **tmux-managed tab** whose split layout the
    /// control session's Viewer owns and reconciles (ADR 006 slice 5e). `Some`
    /// means every native mutation of this tab's tree (split / close / new-tab)
    /// must be redirected to a tmux control command instead, or it fights the
    /// next `%layout-change` reconcile. `None` is an ordinary pane — unchanged.
    pub(super) fn tmux_pane_of(&self, tab: TabId, surface: SurfaceId) -> Option<DisplaySource> {
        self.0
            .borrow()
            .tabs
            .get(&tab)?
            .surfaces
            .get(&surface)?
            .display_source()
    }

    /// Redirect a native window action on a tmux pane surface to its tmux
    /// control-command equivalent (ADR 006 slice 5e). `src` locates the control
    /// surface running `tmux -CC`; `pane_surface` is the tmux pane surface's own
    /// id (the Reconciler's stable `pane_id → SurfaceId` key). The command is
    /// written to the control pty (control mode is in-band); the resulting
    /// `%layout-change` / `%window-add` / `%window-close` reconcile applies the
    /// native effect (create/remove the split or tab). No-op if the control
    /// surface/session is gone.
    pub(super) fn redirect_tmux_action(
        &self,
        src: DisplaySource,
        pane_surface: SurfaceId,
        action: TmuxNativeAction,
    ) {
        let mut state = self.0.borrow_mut();
        if let Some(cs) = state
            .tabs
            .get_mut(&src.control_tab)
            .and_then(|t| t.surfaces.get_mut(&src.control_surface))
        {
            let commands = cs
                .tmux
                .as_mut()
                .map(|sess| match action {
                    TmuxNativeAction::Split { horizontal, before } => {
                        sess.split_pane(pane_surface, horizontal, before)
                    }
                    TmuxNativeAction::NewWindow => sess.new_window(),
                    TmuxNativeAction::KillPane => sess.kill_pane(pane_surface),
                    TmuxNativeAction::SelectPane => sess.select_pane(pane_surface),
                })
                .unwrap_or_default();
            for cmd in &commands {
                cs.send_pty(cmd);
            }
        }
    }

    /// Redirect a native **tab** close on a tmux-managed tab to a tmux
    /// `kill-window` control command (ADR 006 slice 5e — gap 1). `control`
    /// locates the `tmux -CC` control surface; `window_id` is the tmux window
    /// the native tab mirrors (its key in [`ControllerState::tmux_tabs`]). The
    /// command is written to the control pty; the native tab is removed by the
    /// follow-up `list-windows` reconcile (I3) — the caller must NOT close the
    /// native tab directly. No-op if the control surface/session is gone.
    pub(super) fn redirect_tmux_kill_window(&self, control: DisplaySource, window_id: usize) {
        let mut state = self.0.borrow_mut();
        if let Some(cs) = state
            .tabs
            .get_mut(&control.control_tab)
            .and_then(|t| t.surfaces.get_mut(&control.control_surface))
        {
            let commands = cs
                .tmux
                .as_mut()
                .map(|sess| sess.kill_window(window_id))
                .unwrap_or_default();
            for cmd in &commands {
                cs.send_pty(cmd);
            }
        }
    }

    /// Detach the `tmux -CC` client hosted by `control`'s control surface (ADR
    /// 006 slice 5e — orphan teardown / I1). Writes `detach-client` to the
    /// control pty so the client exits and the surface returns to a plain shell,
    /// even under `detach-on-destroy off`. Called from the reconcile when the
    /// last tmux window closes. No-op if the control surface/session is gone.
    fn detach_tmux_control(&self, control: DisplaySource) {
        let mut state = self.0.borrow_mut();
        if let Some(cs) = state
            .tabs
            .get_mut(&control.control_tab)
            .and_then(|t| t.surfaces.get_mut(&control.control_surface))
        {
            let commands = cs
                .tmux
                .as_mut()
                .map(|sess| sess.detach_client())
                .unwrap_or_default();
            for cmd in &commands {
                cs.send_pty(cmd);
            }
        }
    }

    /// If `tab` is a **tmux-window tab** (it mirrors a tmux window under some
    /// live control session), return `(control_tab, control_surface,
    /// window_id)` — everything the window-close delegate needs to redirect a
    /// tab close to `kill-window` (gap 1). `None` for an ordinary tab or the
    /// control tab itself.
    /// Whether `tab` mirrors a tmux window — derived *structurally* from its
    /// surfaces (any display-only tmux pane), not from the
    /// [`tmux_tabs`](ControllerState::tmux_tabs) registry. The close paths use
    /// this as a backstop: a tmux-managed tab must never fall through to the
    /// ordinary close-window path, which shows the wrong dialog and can tear the
    /// whole session down instead of closing one tab. The registry is populated
    /// before a tab goes live, so this should agree with it — but a structural
    /// check cannot be defeated by a future ordering regression.
    pub(super) fn is_tmux_managed_tab(&self, tab: TabId) -> bool {
        let state = self.0.borrow();
        state
            .tabs
            .get(&tab)
            .is_some_and(|t| t.surfaces.values().any(|s| s.display_source().is_some()))
    }

    pub(super) fn tmux_window_tab(&self, tab: TabId) -> Option<(TabId, SurfaceId, usize)> {
        let state = self.0.borrow();
        for (&(ctrl_tab, ctrl_surface), map) in state.tmux_tabs.iter() {
            for (&window_id, &native) in map.iter() {
                if native == tab {
                    return Some((ctrl_tab, ctrl_surface, window_id));
                }
            }
        }
        None
    }

    /// If `tab` hosts a live `tmux -CC` **control surface**, return that
    /// surface's id (gap 4 — window-close teardown). `None` if no surface in the
    /// tab is running control mode.
    pub(super) fn tmux_control_surface_of(&self, tab: TabId) -> Option<SurfaceId> {
        let state = self.0.borrow();
        let t = state.tabs.get(&tab)?;
        t.surfaces
            .iter()
            .find_map(|(sid, s)| s.tmux_session().is_some().then_some(*sid))
    }

    /// Tear down the tmux session hosted by control surface `(control_tab,
    /// control_surface)` (ADR 006 slice 5e — gap 4). Closes every native
    /// tmux-window tab mirroring the session so none are orphaned when the
    /// control window closes, and clears the hidden-control bookkeeping. The
    /// control surface's own pty close detaches the `tmux -CC` client (tmux
    /// keeps the detached session on its server — a clean detach, not an
    /// orphaned server or a zombie). Idempotent.
    pub(super) fn teardown_tmux_control(&self, control_tab: TabId, control_surface: SurfaceId) {
        let key = (control_tab, control_surface);
        let tabs: Vec<TabId> = self
            .0
            .borrow_mut()
            .tmux_tabs
            .remove(&key)
            .map(|m| m.into_values().collect())
            .unwrap_or_default();
        for tab in tabs {
            self.close_tab(tab);
        }
        self.0
            .borrow_mut()
            .tmux_hidden_controls
            .remove(&control_tab);
    }

    /// Redirect a native split-divider drag on a tmux tab to a tmux `resize-pane`
    /// (ADR 006 — I3: tmux owns the layout). `pane_surface` is a display pane on
    /// the before-side of the divider; `width`/`height` its target cell extent.
    /// The native divider is moved by the follow-up `%layout-change` reconcile;
    /// the caller must NOT mutate the native tree. No-op if the control surface
    /// is gone.
    pub(super) fn redirect_tmux_resize_pane(
        &self,
        control: DisplaySource,
        pane_surface: SurfaceId,
        width: Option<usize>,
        height: Option<usize>,
    ) {
        let mut state = self.0.borrow_mut();
        if let Some(cs) = state
            .tabs
            .get_mut(&control.control_tab)
            .and_then(|t| t.surfaces.get_mut(&control.control_surface))
        {
            let commands = cs
                .tmux
                .as_mut()
                .map(|sess| sess.resize_pane(pane_surface, width, height))
                .unwrap_or_default();
            for cmd in &commands {
                cs.send_pty(cmd);
            }
        }
    }
}
