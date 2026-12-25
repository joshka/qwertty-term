//! The ticks that service and draw every pane, and the timers and display link that drive them.

use super::*;

/// How long the display link can be silent before it's bound again. Every display
/// refreshes far more often.
const DISPLAY_LINK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether anyone can see a part of `window`. That isn't so for the tabs behind
/// the current one, and for windows that are minimized, covered, on another space
/// or on a display that sleeps.
pub(super) fn on_screen(window: &NSWindow) -> bool {
    window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
}

/// How long a pane must not change before its scrollback is compressed (upstream
/// `renderer/Thread.zig:756`).
const COMPRESS_AFTER: std::time::Duration = std::time::Duration::from_millis(250);

impl Controller {
    /// Ask the app delegate to re-point the render display link at a visible
    /// window after a control tab's visibility changed. Reached through the
    /// shared [`AppDelegate`] (the render clock lives there). No-op when the
    /// delegate isn't an [`AppDelegate`] or render is pace-timer driven.
    pub(super) fn rebind_render_clock(&self) {
        let mtm = self.0.borrow().mtm;
        if let Some(delegate) = NSApplication::sharedApplication(mtm)
            .delegate()
            .and_then(|d| d.downcast::<AppDelegate>().ok())
        {
            delegate.rebind_display_link();
        }
    }

    /// Pump + render every pane of every live tab. Called each pace tick. A
    /// tab is closed when its *last* pane's shell exits; individual pane exits
    /// collapse the split (handled here via `close_surface`).
    /// The combined pace tick (io-service + render). Used by the fallback
    /// `NSTimer` when there is no `CADisplayLink` (GUI smokes, no screen-backed
    /// window). Behaviorally identical to the historical single tick.
    pub fn tick(&self) {
        self.tick_impl(true);
    }

    /// io-service only — pump each pane (drain the engine's reply bytes to the
    /// pty, service lifecycle/bell/notifications/progress/titles) but do NOT
    /// render. Driven by the steady service timer so it runs regardless of
    /// window visibility: a `CADisplayLink` pauses for occluded/background
    /// windows, but a background terminal must still answer pty queries (DSR/DA)
    /// and service its io. See [`AppDelegate::start_display_link`].
    pub fn tick_service(&self) {
        self.tick_impl(false);
    }

    /// Render/present every pane. Driven by the `CADisplayLink` (vsync). Reads
    /// the engine state that [`Controller::tick_service`] and the io-reader
    /// thread maintain, and presents it at the display refresh — so high-fps
    /// content is subsampled evenly (smooth) instead of on a drifting timer.
    pub fn tick_render(&self) {
        {
            let mut state = self.0.borrow_mut();
            for tab in state.tabs.values_mut() {
                let focused = tab.tree.focused();
                let is_split = tab.tree.len() > 1;
                let window_on_screen = on_screen(&tab.window);
                for (sid, surface) in tab.surfaces.iter_mut() {
                    // Display-only tmux panes have no engine of their own; they
                    // are drawn from the Viewer's pane terminals in
                    // `render_tmux_panes` below. Rendering them here would just
                    // present their empty engine, so skip them.
                    if surface.display_source().is_some() {
                        surface.sync_progress_layer();
                        continue;
                    }
                    if surface.capture_present || (window_on_screen && !surface.view.isHidden()) {
                        surface.render(*sid == focused, is_split);
                    }
                    surface.sync_progress_layer();
                }
            }
        }
        // Draw the display-only tmux pane surfaces from their bound
        // Viewer-owned pane terminals. `tick_impl(true)` (the fallback pace
        // timer) already did this; the display-link render path was missing it,
        // which left tmux panes blank on machines where the display link drives
        // rendering (i.e. normally). ADR 006 slice 5b-native.
        self.render_tmux_panes();
    }

    fn tick_impl(&self, render_panes: bool) {
        // Collect (tab, surface) pairs whose shell exited, plus per-tab focused
        // title/password state, under one borrow. Render every pane.
        let bell_features = self.0.borrow().bell_features;
        let desktop_notifications = self.0.borrow().desktop_notifications;
        let progress_style = self.0.borrow().progress_style;
        let now_tick = std::time::Instant::now();
        let notify_mode = self.0.borrow().notify_on_command_finish;
        // Whether the app is frontmost — the `unfocused` gate needs real user
        // focus (key window + active app), not just a tab's focused pane.
        let app_active = {
            let mtm = self.0.borrow().mtm;
            NSApplication::sharedApplication(mtm).isActive()
        };
        let (
            exited,
            bell_rang,
            window_sizes,
            notifications,
            clipboard,
            command_finishes,
            tmux_events,
        ) = {
            let mut state = self.0.borrow_mut();
            let mut dead: Vec<(TabId, SurfaceId)> = Vec::new();
            // Whether any pane rang this tick — drives the once-per-tick
            // audible/attention effects below (the title indicator is per-tab).
            let mut any_bell = false;
            // Window sizes that programs asked for, applied after the borrow drops.
            let mut window_sizes: Vec<(TabId, SurfaceId, ResizeWindow)> = Vec::new();
            let resize_allowed = state.vt_window_resize_allowed;
            // At most one page in one pane per tick, so that ticks stay short.
            let mut may_compress = state.scrollback_compression;
            // OSC 9/777 desktop notifications observed this tick (across all
            // panes); throttled + delivered after the borrow drops.
            let mut notifications: Vec<(String, String)> = Vec::new();
            // What programs asked of the clipboard, handled after the borrow drops.
            let mut clipboard = ClipboardEvents::default();
            // Commands that finished this tick (OSC 133), with per-surface
            // focus, decided + delivered after the borrow drops. `(tab,
            // exit_code, elapsed, focused)`.
            let mut command_finishes: Vec<(TabId, Option<i32>, std::time::Duration, bool)> =
                Vec::new();
            // tmux control-mode reconcile events observed this tick (ADR 006
            // slice 5b-native): `(tab, control-surface, plan, exit)`.
            // Collected here and applied to native tabs after the per-surface
            // borrow drops (creating/removing tabs needs `&mut state.tabs`,
            // which is borrowed by this loop).
            let mut tmux_events: Vec<TmuxReconcileEvent> = Vec::new();
            // The forced-title override (config `title`); cloned out before the
            // per-tab loop so it doesn't alias the `state.tabs` mutable borrow.
            let forced_title = state.forced_title.clone();
            // `window-subtitle` policy, read before the per-tab loop.
            let subtitle_policy = state.window_subtitle;
            for (tid, tab) in state.tabs.iter_mut() {
                let focused = tab.tree.focused();
                // Whether this tab has more than one pane — the gate for
                // unfocused-split dimming (upstream `isSplit`). A zoomed tab
                // renders only one pane (the zoomed one), which is focused, so
                // no dimming applies while zoomed regardless.
                let is_split = tab.tree.len() > 1;
                let window_on_screen = on_screen(&tab.window);
                let mut password_focused = false;
                for (sid, surface) in tab.surfaces.iter_mut() {
                    let result = surface.pump();
                    // This is in the service tick, because the display link of a
                    // hidden window doesn't fire.
                    let visible = window_on_screen && !surface.view.isHidden();
                    if !visible {
                        surface.release_gpu();
                    }
                    if surface.display.is_none() {
                        surface.search_step();
                        let revision = surface.engine().revision();
                        surface.quiet.observe(revision, now_tick);
                        // The rows of a pane that is scrolled up can be compressed too, and
                        // drawing them would restore them each time.
                        if may_compress
                            && !surface.is_dead()
                            && surface.scrollback_offset == 0
                            && surface.quiet.duration(now_tick) >= COMPRESS_AFTER
                        {
                            may_compress = !surface.engine().compress_scrollback();
                        }
                    }
                    // tmux control-mode: a tree change (plan) or an exit is
                    // recorded for post-borrow application to native tabs.
                    if result.tmux_plan.is_some() || result.tmux_exit || result.tmux_focus.is_some()
                    {
                        tmux_events.push(TmuxReconcileEvent {
                            tab: *tid,
                            surface: *sid,
                            plan: result.tmux_plan,
                            exit: result.tmux_exit,
                            focus: result.tmux_focus,
                        });
                    }
                    if result.exited {
                        dead.push((*tid, *sid));
                    } else {
                        // Poison-dead surface: settle it (shut io down + paint the
                        // crash banner) once, then keep rendering so the banner
                        // shows. It is deliberately NOT pushed onto `dead` — a
                        // crashed pane stays open (unlike a clean child exit) so
                        // the user sees why, and other panes/tabs are unaffected.
                        if surface.is_dead() {
                            surface.settle_dead();
                        }
                        // Selection edge-autoscroll: while a drag is parked
                        // past the pane's top/bottom edge, each tick scrolls
                        // one row and extends the selection (upstream's
                        // ~15ms `selection_scroll` io timer).
                        surface.selection_autoscroll_tick();
                        // OSC 9;4 progress bar: apply a fresh report (when
                        // `progress-style` is on), expire a stale one, then sync
                        // the overlay layer after the frame is drawn.
                        if progress_style && let Some(report) = result.progress_report {
                            surface.set_progress(report, now_tick);
                        }
                        surface.tick_progress_autoclear(now_tick);
                        // Render only on the combined tick; when a display link
                        // drives presentation, `tick_render` does this at vsync.
                        // A display-only tmux pane surface renders a foreign pane
                        // `Terminal` it doesn't own, so it can't be drawn from
                        // this per-surface borrow (the owner is another tab's
                        // control surface); it's drawn afterwards in
                        // `render_tmux_panes`, once this borrow drops.
                        if render_panes
                            && surface.display.is_none()
                            && (visible || surface.capture_present)
                        {
                            surface.render(*sid == focused, is_split);
                            surface.sync_progress_layer();
                        }
                    }
                    // A BEL from any pane marks this tab's title (until the tab
                    // is next focused) and triggers the once-per-tick audible/
                    // attention effects.
                    if result.bell && bell_features.any_active() {
                        if bell_features.title {
                            tab.bell_ringing.set(true);
                        }
                        any_bell = true;
                    }
                    if resize_allowed && let Some(size) = result.resize_window {
                        window_sizes.push((*tid, *sid, size));
                    }
                    let requests = result.clipboard.into_iter();
                    clipboard.requests.extend(requests.map(|r| (*tid, *sid, r)));
                    let requests = result.tmux_clipboard.into_iter();
                    clipboard
                        .tmux_requests
                        .extend(requests.map(|(pane, r)| ((*tid, *sid), pane, r)));
                    // Collect any OSC 9/777 notification (dropped here when
                    // `desktop-notifications` is off — the core-level gate).
                    if desktop_notifications && let Some(n) = result.notification {
                        notifications.push(n);
                    }
                    // Collect a finished command (OSC 133) for command-finish
                    // notification, unless the feature is off.
                    if notify_mode != crate::notify::NotifyOnCommandFinish::Never
                        && let Some((exit_code, elapsed)) = result.command_finished
                    {
                        let focused_here =
                            app_active && tab.window.isKeyWindow() && *sid == focused;
                        command_finishes.push((*tid, exit_code, elapsed, focused_here));
                    }
                    if *sid == focused
                        && let Some(active) = result.password
                    {
                        password_focused = active;
                    }
                }
                tab.update_window_title(password_focused, forced_title.as_deref());
                tab.update_window_subtitle(subtitle_policy);
                // Expire the resize overlay once its lifetime elapses.
                tab.tick_resize_overlay(now_tick);
            }
            (
                dead,
                any_bell,
                window_sizes,
                notifications,
                clipboard,
                command_finishes,
                tmux_events,
            )
        };
        // Apply tmux control-mode reconcile events with the per-surface borrow
        // released (creating/removing native tabs needs `&mut state.tabs`).
        if !tmux_events.is_empty() {
            self.apply_tmux_reconciles(tmux_events);
        }
        self.refresh_tab_strips();
        // Draw every display-only tmux pane surface from its (foreign) pane
        // `Terminal`. Done every render tick, not just on a tree change: `%output`
        // updates pane terminals continuously without a reconcile. Runs with no
        // controller borrow held (it takes its own two-phase borrow to read one
        // tab's control session and draw into another).
        if render_panes {
            self.render_tmux_panes();
        }
        // Fire the once-per-tick audible/attention bell effects with no
        // controller borrow held (these are AppKit calls). The per-tab title
        // indicator was already set inside the borrow above.
        if bell_rang {
            if bell_features.system {
                // System alert sound (respects the user's alert-volume; a
                // no-op when the system alert sound is muted).
                objc2_app_kit::NSBeep();
            }
            if bell_features.attention {
                // Bounce the Dock icon until the app is activated (macOS
                // ignores this while the app is already active/frontmost).
                let mtm = self.0.borrow().mtm;
                NSApplication::sharedApplication(mtm).requestUserAttention(
                    objc2_app_kit::NSRequestUserAttentionType::InformationalRequest,
                );
            }
        }
        for (tab, surface, size) in window_sizes {
            self.resize_window_to(tab, surface, size);
        }
        self.handle_clipboard_events(clipboard);
        // Rate-limit the collected desktop notifications (1/sec global + 5s
        // identical dedup, matching upstream's core throttle) under a short
        // borrow, then deliver the admitted ones with no borrow held.
        if !notifications.is_empty() {
            let admitted: Vec<(String, String)> = {
                let state = self.0.borrow();
                let mut throttle = state.notification_throttle.borrow_mut();
                let now = std::time::Instant::now();
                notifications
                    .into_iter()
                    .filter(|(title, body)| {
                        throttle.admit(
                            &crate::notify::Notification::new(title.clone(), body.clone()),
                            now,
                        )
                    })
                    .collect()
            };
            for (title, body) in admitted {
                self.deliver_notification(&title, &body);
            }
        }
        // Command-finish notifications (OSC 133): apply the mode/threshold gate,
        // then fire the configured effect(s) with no borrow held.
        for (tid, exit_code, elapsed, focused) in command_finishes {
            let (action, after) = {
                let s = self.0.borrow();
                (
                    s.notify_on_command_finish_action,
                    s.notify_on_command_finish_after,
                )
            };
            if !crate::notify::should_notify_command_finish(notify_mode, focused, elapsed, after) {
                continue;
            }
            if action.bell {
                // Mark the tab title + beep + dock attention (the bell path).
                let mtm = {
                    let s = self.0.borrow();
                    if let Some(t) = s.tabs.get(&tid) {
                        t.bell_ringing.set(true);
                    }
                    s.mtm
                };
                objc2_app_kit::NSBeep();
                NSApplication::sharedApplication(mtm).requestUserAttention(
                    objc2_app_kit::NSRequestUserAttentionType::InformationalRequest,
                );
            }
            if action.notify {
                let notif = crate::notify::command_finish_notification(exit_code, elapsed);
                let admit = {
                    let s = self.0.borrow();
                    let mut throttle = s.notification_throttle.borrow_mut();
                    throttle.admit(&notif, std::time::Instant::now())
                };
                if admit {
                    self.deliver_notification(&notif.title, &notif.body);
                }
            }
        }
        for (tab, surface) in exited {
            self.close_surface(tab, surface);
        }
        // Quit when the last tab's last pane exits — but only if
        // `quit-after-last-window-closed` is set (default false on macOS: the
        // app stays running with no windows, standard macOS behavior).
        if self.tab_count() == 0 && self.0.borrow().quit_after_last_window_closed {
            let mtm = self.0.borrow().mtm;
            NSApplication::sharedApplication(mtm).terminate(None);
        }
    }
}

impl AppDelegate {
    /// Start the ~16 ms pace timer (repeating) on the main run loop.
    pub(super) fn start_pace_timer(&self) {
        let interval = 1.0 / 60.0;
        let target: &AnyObject = self.as_ref();
        // SAFETY: the delegate outlives the timer; the selector is implemented
        // on this class; main-thread call.
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                target,
                sel!(ghosttyPaceTick:),
                None,
                true,
            );
        }
    }

    /// Start the ~60 Hz service timer (io-service only, no render), paired with
    /// the display link. Repeating, on the main run loop.
    pub(super) fn start_service_timer(&self) {
        let interval = 1.0 / 60.0;
        let target: &AnyObject = self.as_ref();
        // SAFETY: the delegate outlives the timer; the selector is implemented
        // on this class; main-thread call.
        unsafe {
            let _ = objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                target,
                sel!(ghosttyServiceTick:),
                None,
                true,
            );
        }
    }

    /// Start a `CADisplayLink` render clock, synced to the first window's
    /// display refresh, firing `ghosttyRenderTick:`. Returns `false` (caller
    /// should fall back to the combined `NSTimer` pace tick) when there's no
    /// screen-backed content view to bind to.
    ///
    /// An `NSTimer` isn't phase-locked to the display, so on a 120 Hz ProMotion
    /// panel its presents land at drifting, uneven times relative to vsync and
    /// high-fps content (e.g. a full-screen animation) judders. A display link
    /// is a vsync callback, so presents land on refresh boundaries and the
    /// subsampling of fast content stays even and smooth. `NSView.displayLink`
    /// (macOS 14+) gives a main-thread `CADisplayLink`, so the AppKit/Metal
    /// present needs no cross-thread marshaling (unlike classic `CVDisplayLink`).
    /// Render is split onto the link while io-service stays on the steady
    /// [`start_service_timer`](Self::start_service_timer) — the link pauses for
    /// occluded windows, but a background terminal must still service its io.
    pub(super) fn start_display_link(&self) -> bool {
        let Some(window) = self.ivars().controller.active_window() else {
            return false;
        };
        self.bind_display_link(&window)
    }

    /// Bind (or rebind) the render [`CADisplayLink`] to `window`'s content view,
    /// replacing any current link. Factored out of [`start_display_link`] so the
    /// link can be re-pointed at a different window when the one it was bound to
    /// is ordered out (a display link pauses for its occluded view). Returns
    /// `false` when the window has no screen-backed content view.
    fn bind_display_link(&self, window: &NSWindow) -> bool {
        let Some(view) = window.contentView() else {
            return false;
        };
        // Drop the previous link (if any) before creating the new one.
        if let Some(old) = self.ivars().display_link.borrow_mut().take() {
            old.invalidate();
        }
        // SAFETY: main thread; `self` (the target) outlives the link, retained
        // in `display_link` below; `ghosttyRenderTick:` is implemented on this
        // class. The link auto-associates with the view's display and re-tracks
        // if the view moves to another screen.
        let link = unsafe { view.displayLinkWithTarget_selector(self, sel!(ghosttyRenderTick:)) };
        // SAFETY: main run loop; common modes keep it firing during modal /
        // event-tracking loops (window resize, menus).
        unsafe {
            let run_loop = NSRunLoop::mainRunLoop();
            link.addToRunLoop_forMode(&run_loop, NSRunLoopCommonModes);
        }
        *self.ivars().display_link.borrow_mut() = Some(link);
        *self.ivars().display_link_window.borrow_mut() = objc2::rc::Weak::new(window);
        self.ivars()
            .display_link_fired
            .set(std::time::Instant::now());
        true
    }

    /// Bind the display link to another window if its own can't be seen any more.
    ///
    /// All panes are drawn from one link, and a link pauses while its view is
    /// hidden or not on a display. Without this, closing or minimizing the window
    /// that has the link, or selecting another tab, can stop drawing everywhere.
    /// Runs on the service timer, which doesn't depend on any window.
    pub(super) fn check_display_link(&self) {
        let ivars = self.ivars();
        if ivars.display_link.borrow().is_none() {
            return;
        }
        let visible = ivars
            .display_link_window
            .borrow()
            .load()
            .is_some_and(|w| on_screen(&w));
        // The timeout is for a link that pauses for another reason.
        if visible && ivars.display_link_fired.get().elapsed() < DISPLAY_LINK_TIMEOUT {
            return;
        }
        if let Some(window) = ivars.controller.first_visible_window()
            && on_screen(&window)
        {
            self.bind_display_link(&window);
        }
    }

    /// Re-point the render display link at a currently-visible window. Called
    /// when a tmux control tab is hidden/restored: the link was bound to that
    /// window's view and a `CADisplayLink` pauses for an occluded view, which
    /// would otherwise stall the whole render loop. No-op when render is driven
    /// by the pace `NSTimer` (no link exists — GUI smokes / no screen-backed
    /// window). If no visible window remains, [`Self::check_display_link`] waits
    /// for one.
    pub(crate) fn rebind_display_link(&self) {
        if self.ivars().display_link.borrow().is_none() {
            return;
        }
        if let Some(window) = self.ivars().controller.first_visible_window() {
            self.bind_display_link(&window);
        }
    }
}
