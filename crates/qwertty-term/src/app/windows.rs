//! Making and styling windows, and their delegates.

use super::tab_strip::TabStripWindow;
use super::*;
use crate::config::MacTitlebarStyle;
use crate::config::WindowCloseTabFocus;

/// Apply `window-save-state` to the `NSQuitAlwaysKeepsWindows` standard user
/// default that AppKit reads at quit to decide whether to persist/restore
/// windows: `never` → false, `always` → true, `default` → remove the override
/// (system setting applies). Port of upstream `AppDelegate`'s equivalent.
pub(super) fn apply_window_save_state_default(state: crate::config::WindowSaveState) {
    use crate::config::WindowSaveState as W;
    let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str("NSQuitAlwaysKeepsWindows");
    match state {
        W::Never => defaults.setBool_forKey(false, &key),
        W::Always => defaults.setBool_forKey(true, &key),
        W::Default => defaults.removeObjectForKey(&key),
    }
}

/// Build the resize-overlay HUD label: a rounded, semi-transparent dark badge
/// with centered white text, hidden until first shown. Non-interactive.
pub(super) fn make_resize_overlay_field(
    mtm: MainThreadMarker,
) -> Retained<objc2_app_kit::NSTextField> {
    let field = objc2_app_kit::NSTextField::new(mtm);
    field.setEditable(false);
    field.setSelectable(false);
    field.setBezeled(false);
    field.setBordered(false);
    field.setDrawsBackground(true);
    field.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(
        0.0, 0.0, 0.0, 0.72,
    )));
    field.setTextColor(Some(&NSColor::whiteColor()));
    field.setAlignment(objc2_app_kit::NSTextAlignment::Center);
    field.setHidden(true);
    field.setWantsLayer(true);
    if let Some(layer) = field.layer() {
        layer.setCornerRadius(5.0);
        layer.setMasksToBounds(true);
    }
    field
}

/// Build an `NSWindow` sized to the initial content, tabbing-enabled, hosting
/// `content_view` (the tab's split container) as its content view. `tabbing_mode`
/// comes from `window-show-tab-bar` (`Auto`→`.automatic`, `Always`→`.preferred`,
/// `Never`→`.disallowed`). With [`MacTitlebarStyle::Tabs`] the caller adds the tab strip.
pub(super) fn make_window(
    mtm: MainThreadMarker,
    content_view: &NSView,
    tabbing_mode: NSWindowTabbingMode,
    titlebar_style: MacTitlebarStyle,
) -> Retained<NSWindow> {
    let content = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(INITIAL_WIDTH, INITIAL_HEIGHT),
    );
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;

    let window = match titlebar_style {
        MacTitlebarStyle::Tabs => TabStripWindow::open(mtm, content, style),
        MacTitlebarStyle::Native => unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                content,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        },
    };

    unsafe {
        window.setTitle(&NSString::from_str("qwertty-term"));
        // Native tabbing: `.automatic` (the AppKit default) lets a lone window
        // stay tab-bar-free, matching macOS convention (and real Ghostty) —
        // the tab bar only appears once a window has 2+ tabs. This does not
        // affect Cmd-T: `new_tab_in` always calls `addTabbedWindow:ordered:`
        // explicitly (below), which groups windows into the same tabbed
        // window regardless of `tabbingMode`; that mode only governs the
        // *implicit* behavior AppKit applies to windows opened without an
        // explicit group (e.g. Cmd-N's `new_window`). The default `.automatic`
        // keeps a lone window tab-bar-free. `window-show-tab-bar = always`
        // (`.preferred`) forces the tab bar always-on even for a single window
        // (what used to be the unconditional default — the reported "empty dark
        // strip" bug when it wasn't opt-in); `never` (`.disallowed`) suppresses
        // native tabbing entirely so new tabs open as windows.
        window.setTabbingMode(tabbing_mode);
        window.setContentView(Some(content_view));
        window.setReleasedWhenClosed(false);
    }
    window
}

/// Put a new window where it doesn't hide the window the user is on: a step down and to the right,
/// or in the middle of the screen if there is none. AppKit starts over at the top when it runs out
/// of screen. Upstream does this in `TerminalController.applyCascade`.
pub(super) fn place_window(window: &NSWindow, previous: Option<&NSWindow>) {
    let previous = previous.filter(|previous| {
        previous.isVisible() && !previous.styleMask().contains(NSWindowStyleMask::FullScreen)
    });
    match previous {
        Some(previous) => {
            // From zero, a window stays where it is and only tells where the next one goes.
            let next = previous.cascadeTopLeftFromPoint(NSPoint::new(0.0, 0.0));
            window.cascadeTopLeftFromPoint(next);
        }
        None => window.center(),
    }
}

/// Run `f`, and return whether AppKit got through it without throwing an exception. An exception
/// that nobody catches ends the app.
fn without_exception(what: &str, f: impl FnOnce()) -> bool {
    let result = objc2::exception::catch(std::panic::AssertUnwindSafe(f));
    if let Err(exception) = &result {
        let reason = exception.as_ref().map(|e| e.to_string());
        eprintln!(
            "qwertty-term: {what} failed: {}",
            reason.unwrap_or_default()
        );
    }
    result.is_ok()
}

/// Give all tabs of the window that `tab` is in the place and size that the user sees. A tab that
/// isn't selected can still have those of another time, such as full screen, and a group takes over
/// the size of the tab that others are added to.
pub(super) fn align_tabs(tab: &NSWindow) {
    let Some(group) = tab.tabGroup() else { return };
    let Some(selected) = group.selectedWindow() else {
        return;
    };
    let windows = group.windows();
    let is_full = |w: &NSWindow| w.styleMask().contains(NSWindowStyleMask::FullScreen);
    if windows.iter().any(|window| is_full(&window)) {
        return;
    }
    let frame = selected.frame();
    for window in windows.iter().filter(|window| window.frame() != frame) {
        window.setFrame_display(frame, false);
    }
}

/// Add `window` as a tab after (`Above`) or before `anchor`. If AppKit refuses, it stays a window
/// of its own.
pub(super) fn add_tab(anchor: &NSWindow, window: &NSWindow, order: NSWindowOrderingMode) {
    align_tabs(anchor);
    without_exception("adding a tab", || {
        anchor.addTabbedWindow_ordered(window, order);
    });
}

/// Show a new window and make it key. AppKit can throw here while it selects a new tab, if it lost
/// track of the windows of a group in full screen (upstream `showWindowSafely`).
pub(super) fn show_window(window: &NSWindow) {
    without_exception("showing a window", || window.makeKeyAndOrderFront(None));
}

/// Let macOS save and restore `window`, or not (`window-save-state`).
pub(super) fn set_window_restorable(window: &NSWindow, restorable: bool) {
    window.setRestorable(restorable);
    if restorable {
        // Give the window a stable identifier + name the app delegate as its
        // restoration class so AppKit re-provides it on relaunch (the delegate
        // hands back the launch window and refills content via the window
        // delegate's `didDecodeRestorableState`). Content is encoded there.
        window.setIdentifier(Some(&NSString::from_str(WINDOW_RESTORATION_IDENTIFIER)));
        unsafe {
            window.setRestorationClass(Some(<AppDelegate as objc2::ClassType>::class()));
        }
    }
}

/// Apply the `window-theme` appearance to `window`. `bg` is the terminal
/// background (0–255 sRGB), used only for the `auto` luminosity decision.
/// Mirrors upstream `NSAppearance+Extension.swift`:
///
/// - `Light` → aqua; `Dark` → darkAqua.
/// - `Auto` → aqua when the background is light (luminance > 0.5), else darkAqua.
/// - `System` / `Ghostty` → `None` (clear any override; follow the system).
pub(super) fn apply_window_theme(
    window: &NSWindow,
    theme: crate::config::WindowTheme,
    bg: (u8, u8, u8),
) {
    use crate::config::WindowTheme as T;
    use objc2_app_kit::NSAppearance;
    use objc2_app_kit::NSAppearanceCustomization;
    use objc2_app_kit::NSAppearanceNameAqua;
    use objc2_app_kit::NSAppearanceNameDarkAqua;

    // Which built-in appearance to force, or `None` to follow the system.
    // SAFETY: reading the framework's `NSAppearanceName` string statics.
    let name = unsafe {
        match theme {
            T::Light => Some(NSAppearanceNameAqua),
            T::Dark => Some(NSAppearanceNameDarkAqua),
            T::Auto if background_is_light(bg) => Some(NSAppearanceNameAqua),
            T::Auto => Some(NSAppearanceNameDarkAqua),
            // `System` and (on macOS) `Ghostty` follow the system appearance.
            T::System | T::Ghostty => None,
        }
    };
    let appearance = name.and_then(NSAppearance::appearanceNamed);
    window.setAppearance(appearance.as_deref());
}

/// Whether a background color reads as "light" — perceived luminance > 0.5,
/// matching upstream `OSColor.isLightColor` / `.luminance`
/// (`OSColor+Extension.swift`: `0.299r + 0.587g + 0.114b`).
pub(super) fn background_is_light((r, g, b): (u8, u8, u8)) -> bool {
    let lum = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
    lum / 255.0 > 0.5
}

/// The smallest grid that a program can shrink a window to, so that it can't hide its output
/// (`Surface.zig:57`).
const MIN_REQUESTED_COLUMNS: u16 = 40;
const MIN_REQUESTED_ROWS: u16 = 10;

/// The size in points of a pane with the grid in `request`, or zero for a dimension to keep.
fn requested_size(request: ResizeWindow, cell: (u32, u32), scale: f64) -> NSSize {
    let ResizeWindow::Grid { rows, columns } = request;
    let points = |cells: u16, min: u16, cell: u32| match cells {
        0 => 0.0,
        _ => (f64::from(cells.max(min)) * f64::from(cell) / scale).ceil(),
    };
    NSSize::new(
        points(columns, MIN_REQUESTED_COLUMNS, cell.0),
        points(rows, MIN_REQUESTED_ROWS, cell.1),
    )
}

/// The frame of a window after its only pane changes from `pane` to `size`. The top left corner
/// stays where it is, unless the window would leave the screen. Port of `resizeWindow`
/// (`TerminalController.swift:1444`).
fn resized_frame(frame: NSRect, screen: NSRect, pane: NSSize, size: NSSize) -> NSRect {
    let change = |to: f64, from: f64| if to > 0.0 { to - from } else { 0.0 };
    let width = (frame.size.width + change(size.width, pane.width)).min(screen.size.width);
    let height = (frame.size.height + change(size.height, pane.height)).min(screen.size.height);
    let top = frame.origin.y + frame.size.height;
    // At most the size of the screen, so there is always room.
    let x = (frame.origin.x)
        .min(screen.origin.x + screen.size.width - width)
        .max(screen.origin.x);
    let y = (top - height)
        .min(screen.origin.y + screen.size.height - height)
        .max(screen.origin.y);
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

impl Controller {
    /// Resize the window as the program in `surface` asked. Ignored if that would resize other
    /// panes or tabs too, and for the quick terminal and full screen windows.
    pub(super) fn resize_window_to(&self, tab: TabId, surface: SurfaceId, request: ResizeWindow) {
        let (window, pane, size) = {
            let state = self.0.borrow();
            let Some(t) = state.tabs.get(&tab).filter(|_| tab != QUICK_TERMINAL_TAB) else {
                return;
            };
            let Some(s) = t.surfaces.get(&surface).filter(|s| s.tmux.is_none()) else {
                return;
            };
            if t.surfaces.len() != 1 {
                return;
            }
            let cell = (s.font.cell_width, s.font.cell_height);
            let size = requested_size(request, cell, s.scale);
            (t.window.clone(), s.view.frame().size, size)
        };
        let has_tabs = window.tabbedWindows().is_some_and(|tabs| tabs.len() > 1);
        if has_tabs || window.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return;
        }
        let mtm = self.0.borrow().mtm;
        let Some(screen) = window.screen().or_else(|| NSScreen::mainScreen(mtm)) else {
            return;
        };
        let frame = resized_frame(window.frame(), screen.visibleFrame(), pane, size);
        window.setFrame_display(frame, true);
    }
}

/// The tab to show before the one at `closing` closes, if AppKit's own choice isn't right. AppKit
/// takes the tab on the right, or the last one that is left.
fn tab_to_select(focus: WindowCloseTabFocus, selected: usize, closing: usize) -> Option<usize> {
    match focus {
        WindowCloseTabFocus::Left if selected == closing => closing.checked_sub(1),
        _ => None,
    }
}

impl Controller {
    /// Do what `window-close-tab-focus` says, just before `window` closes. Port of
    /// `selectTabBeforeClosing` (`TerminalController.swift:763`).
    pub(super) fn select_tab_before_closing(&self, window: &NSWindow) {
        let focus = self.0.borrow().window_close_tab_focus;
        let Some(group) = window.tabGroup() else {
            return;
        };
        let tabs = group.windows();
        let position = |w: &NSWindow| tabs.iter().position(|tab| std::ptr::eq(&*tab, w));
        let selected = group.selectedWindow().and_then(|w| position(&w));
        if let (Some(selected), Some(closing)) = (selected, position(window))
            && let Some(index) = tab_to_select(focus, selected, closing)
        {
            // This makes the tab active, which borrows the controller.
            show_window(&tabs.objectAtIndex(index));
        }
    }

    /// Do `move_tab_to_new_window`. Returns whether there was anything to move: a lone tab
    /// already has a window of its own.
    pub(super) fn move_tab_to_new_window(&self, tab: TabId) -> bool {
        let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
        let Some(window) = window else {
            return false;
        };
        let has_others = window
            .tabGroup()
            .is_some_and(|group| group.windows().len() > 1);
        if has_others {
            window.moveTabToNewWindow(None);
        }
        has_others
    }
}

/// Hide the three standard traffic-light window buttons (close/miniaturize/
/// zoom) for `macos-window-buttons = hidden` (upstream
/// `TerminalWindow.swift:570-573`).
pub(super) fn hide_window_buttons(window: &NSWindow) {
    use objc2_app_kit::NSWindowButton;
    for button in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(b) = window.standardWindowButton(button) {
            b.setHidden(true);
        }
    }
}

/// The `NSPopUpMenuWindowLevel` — high enough to render over the menu bar and
/// off-screen, which upstream found is the level a dropdown needs
/// (`QuickTerminalController.swift:445`, `window.level = .popUpMenu`). The
/// AppKit constant isn't surfaced by objc2, so use its documented raw value.
pub(super) const POPUP_MENU_WINDOW_LEVEL: NSWindowLevel = 101;

/// Build the borderless, key-capable window that hosts the quick-terminal
/// surface. Borderless so it reads as a dropdown (no titlebar/controls);
/// [`QuickTerminalWindow`] overrides `canBecomeKeyWindow` so typing works;
/// `Resizable` in the mask so `setFrame` animates the size cleanly. Never
/// added to a native tab group.
pub(super) fn make_quick_terminal_window(
    mtm: MainThreadMarker,
    content_view: &NSView,
) -> Retained<NSWindow> {
    let content = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(INITIAL_WIDTH, INITIAL_HEIGHT),
    );
    // Borderless + resizable/titled-less. A borderless window can still be
    // resized programmatically via setFrame (needed for the slide animation).
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable;

    // `.set_ivars(())` converts the `Allocated` into the `PartialInit` receiver
    // objc2 requires for a super-init of a defined class (the subclass has no
    // ivars, so `()`).
    let alloc = QuickTerminalWindow::alloc(mtm).set_ivars(());
    // SAFETY: standard designated NSWindow initializer via the subclass.
    let window: Retained<QuickTerminalWindow> = unsafe {
        msg_send![
            super(alloc),
            initWithContentRect: content,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false
        ]
    };
    let window: Retained<NSWindow> = window.into_super();
    unsafe {
        window.setReleasedWhenClosed(false);
        // Never participates in native tabbing.
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.setContentView(Some(content_view));
    }
    window
}

/// Slide `window` to `frame` and fade to `alpha` over `duration` seconds,
/// ease-in (upstream `QuickTerminalController` animates at
/// `quick-terminal-animation-duration` with `.easeIn`). If `completion` is
/// given it runs on the main thread when the animation ends (used to
/// `orderOut` the dropdown after it slides away). No controller borrow is held
/// across this call — the completion re-enters AppKit safely.
pub(super) fn run_window_slide(
    window: &NSWindow,
    frame: NSRect,
    alpha: f64,
    duration: f64,
    completion: Option<Box<dyn Fn()>>,
) {
    let animator = window.animator();
    let changes = block2::RcBlock::new(move |ctx: core::ptr::NonNull<NSAnimationContext>| {
        // SAFETY: `ctx` is the live animation context AppKit passes in.
        let ctx = unsafe { ctx.as_ref() };
        ctx.setDuration(duration);
        let ease_in = unsafe {
            objc2_quartz_core::CAMediaTimingFunction::functionWithName(
                objc2_quartz_core::kCAMediaTimingFunctionEaseIn,
            )
        };
        ctx.setTimingFunction(Some(&ease_in));
        // The animator proxy makes these property sets animate.
        animator.setFrame_display(frame, true);
        animator.setAlphaValue(alpha);
    });
    // The completion (if any) is already a `Box<dyn Fn()>`, whose `IntoBlock`
    // `Dyn` is `dyn Fn()`, so `RcBlock::new` yields the `RcBlock<dyn Fn()>` the
    // AppKit binding expects directly.
    let completion_block = completion.map(block2::RcBlock::new);
    NSAnimationContext::runAnimationGroup_completionHandler(&changes, completion_block.as_deref());
}

/// Set `window`'s background colour to `(r, g, b)` (0–255 sRGB), so any sub-cell
/// remainder of the content area not covered by the terminal surface reads as
/// terminal background rather than the default system chrome grey.
pub(super) fn set_window_background(window: &NSWindow, (r, g, b): (u8, u8, u8)) {
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(
        r as f64 / 255.0,
        g as f64 / 255.0,
        b as f64 / 255.0,
        1.0,
    );
    window.setBackgroundColor(Some(&color));
}

/// Whether `window`'s background colour matches `(r, g, b)` (0–255 sRGB) within a
/// 1/255 rounding tolerance. Used by the geometry smoke to confirm the window
/// background was painted the terminal colour so any sub-cell remainder strip is
/// seamless. Converts the window colour into the sRGB space first (a named/system
/// colour has no direct components).
pub(super) fn window_bg_matches(window: &NSWindow, (r, g, b): (u8, u8, u8)) -> bool {
    let color = window.backgroundColor();
    let Some(srgb) = color.colorUsingColorSpace(&objc2_app_kit::NSColorSpace::sRGBColorSpace())
    else {
        return false;
    };
    let cr = (srgb.redComponent() * 255.0).round() as i32;
    let cg = (srgb.greenComponent() * 255.0).round() as i32;
    let cb = (srgb.blueComponent() * 255.0).round() as i32;
    (cr - r as i32).abs() <= 1 && (cg - g as i32).abs() <= 1 && (cb - b as i32).abs() <= 1
}

// ---------------------------------------------------------------------------
// Per-window delegate: keep the controller's active tab in sync with the OS
// ---------------------------------------------------------------------------

/// Ivars for a per-window delegate: the controller and the tab this window
/// hosts. When the OS makes this window key (tab switch, click, Cmd-`{`/`}`),
/// [`WindowDelegate`] tells the controller which tab is now active, so
/// menu-driven actions (Copy/Paste/New Tab/Close/font-size) target the tab the
/// user is actually looking at rather than whichever tab was created last.
pub struct WindowDelegateIvars {
    controller: Controller,
    tab: TabId,
}

define_class!(
    // SAFETY: NSObject subclass implementing NSWindowDelegate; no unsafe Drop.
    #[unsafe(super(NSObject))]
    #[name = "QwerttyTermWindowDelegate"]
    #[ivars = WindowDelegateIvars]
    #[thread_kind = MainThreadOnly]
    pub struct WindowDelegate;

    unsafe impl NSObjectProtocol for WindowDelegate {}

    unsafe impl NSWindowDelegate for WindowDelegate {
        /// The window's close button (or Cmd-W routed to the window) was hit.
        ///
        /// Three cases (ADR 006 tmux lifecycle):
        /// - **tmux-window tab** (gap 1): redirect the close to a tmux
        ///   `kill-window` and **veto** the native close (`false`) — tmux owns
        ///   the layout, so the native tab is removed by the resulting
        ///   `%window-close` / `list-windows` reconcile, not here (I3).
        /// - **tmux control tab** (gap 4): closing the `tmux -CC` host window
        ///   ends the session; tear down its mirrored tmux tabs (so none are
        ///   orphaned), then proceed with the close (the pty close detaches the
        ///   client cleanly).
        /// - **ordinary tab**: gate on `confirm-close-surface`. Returning
        ///   `false` vetoes the close (the user cancelled); `true` proceeds.
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSObject) -> bool {
            let ivars = self.ivars();
            let controller = &ivars.controller;
            let tab = ivars.tab;
            // Gap 1: a tmux-window tab close becomes `kill-window`; veto the
            // native close so the reconcile removes the tab.
            if let Some((ctrl_tab, ctrl_surface, window_id)) = controller.tmux_window_tab(tab) {
                controller.redirect_tmux_kill_window(
                    DisplaySource {
                        control_tab: ctrl_tab,
                        control_surface: ctrl_surface,
                    },
                    window_id,
                );
                false
            } else if controller.is_tmux_managed_tab(tab) {
                // A tmux-window tab we could not resolve to a window id: veto the
                // close instead of falling through to the window path below,
                // which would show the close-*window* dialog and can tear down
                // every mirrored tab.
                false
            } else {
                // Gap 4: closing the control window ends the session — tear the
                // mirrored tmux tabs down before the window goes.
                if let Some(ctrl_surface) = controller.tmux_control_surface_of(tab) {
                    controller.teardown_tmux_control(tab, ctrl_surface);
                }
                let close = controller.confirm_close_window(tab);
                let window = controller
                    .0
                    .borrow()
                    .tabs
                    .get(&tab)
                    .map(|t| t.window.clone());
                if close && let Some(window) = window {
                    controller.select_tab_before_closing(&window);
                }
                close
            }
        }

        /// The window (tab) became key: mark its tab active in the controller and
        /// route focus-IN to its focused pane (per-pane mode-1004 reporting +
        /// password poll). A focused-pane 1004 app sees `CSI I` on window focus.
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            let ivars = self.ivars();
            ivars.controller.set_active(ivars.tab);
            ivars.controller.tab_window_focus(ivars.tab, true);
        }

        /// The window (tab) resigned key (another window/app took focus): route
        /// focus-OUT to this tab's focused pane only (`CSI O` under mode 1004,
        /// password poll off). The other panes are already unfocused. This is the
        /// window half of upstream `Surface.focusCallback(false)`.
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            let ivars = self.ivars();
            ivars.controller.tab_window_focus(ivars.tab, false);
        }

        /// The window resized: reflow the tab to the new view size (and
        /// re-apply the layer's contentsScale). Without this the grid + surface
        /// stay frozen at the initial content size while the view grows, so the
        /// terminal fills only the initial corner of a resized window.
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            let ivars = self.ivars();
            ivars.controller.resync_tab_geometry(ivars.tab);
        }

        /// The window's backing properties changed — most importantly the
        /// backing-scale factor when the window moves between a Retina and a
        /// non-Retina display. Re-resolve the scale and rebuild so the
        /// device-pixel surface and the layer's contentsScale match the new
        /// display (the cross-display half of the "blank window" bug).
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _notification: &NSNotification) {
            let ivars = self.ivars();
            ivars.controller.resync_tab_geometry(ivars.tab);
        }

        /// `window-save-state`: encode this window's restorable session (its
        /// split tree + per-pane cwd) into the state coder. macOS calls this when
        /// it snapshots restorable state (window-save-state must not be `never`,
        /// which leaves the window non-restorable so this never fires).
        #[unsafe(method(window:willEncodeRestorableState:))]
        fn window_will_encode_restorable_state(&self, _window: &NSWindow, state: &NSCoder) {
            let ivars = self.ivars();
            ivars.controller.encode_session_into(state, ivars.tab);
        }

        /// `window-save-state`: decode a session previously encoded above and
        /// rebuild its split content into this window's tab. Fires when macOS
        /// hands a restored window its saved state on relaunch.
        #[unsafe(method(window:didDecodeRestorableState:))]
        fn window_did_decode_restorable_state(&self, _window: &NSWindow, state: &NSCoder) {
            let ivars = self.ivars();
            if let Some(session) = Controller::decode_session_from(state) {
                ivars
                    .controller
                    .restore_content_into_tab(ivars.tab, &session);
            }
        }
    }
);

impl WindowDelegate {
    /// Create a window delegate bound to `controller` + `tab`.
    pub(super) fn new(mtm: MainThreadMarker, controller: Controller, tab: TabId) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WindowDelegateIvars { controller, tab });
        unsafe { msg_send![super(this), init] }
    }
}

// ---------------------------------------------------------------------------
// Quick terminal (dropdown) — window subclass + delegate
// ---------------------------------------------------------------------------

define_class!(
    // SAFETY: NSWindow subclass overriding only `canBecomeKeyWindow`/
    // `canBecomeMainWindow` (a borderless window returns NO by default, which
    // would keep keystrokes from ever reaching the dropdown). No ivars, no
    // unsafe Drop.
    #[unsafe(super(NSWindow))]
    #[name = "QwerttyTermQuickTerminalWindow"]
    #[thread_kind = MainThreadOnly]
    pub struct QuickTerminalWindow;

    impl QuickTerminalWindow {
        /// A borderless window must opt in to key status, else the terminal
        /// view never becomes first responder and no typing works.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

/// Ivars for the quick-terminal window delegate: just the controller (the QT
/// tab id is the fixed [`QUICK_TERMINAL_TAB`]).
pub struct QuickTermDelegateIvars {
    controller: Controller,
}

define_class!(
    // SAFETY: NSObject subclass implementing NSWindowDelegate; no unsafe Drop.
    #[unsafe(super(NSObject))]
    #[name = "QwerttyTermQuickTermDelegate"]
    #[ivars = QuickTermDelegateIvars]
    #[thread_kind = MainThreadOnly]
    pub struct QuickTermDelegate;

    unsafe impl NSObjectProtocol for QuickTermDelegate {}

    unsafe impl NSWindowDelegate for QuickTermDelegate {
        /// The dropdown became key: route focus-IN to its surface (mode-1004
        /// reporting + password poll), matching a normal tab's window. It is
        /// deliberately NOT marked the *active* registry tab (the QT isn't in
        /// the registry).
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            self.ivars()
                .controller
                .tab_window_focus(QUICK_TERMINAL_TAB, true);
        }

        /// The dropdown resigned key (focus moved elsewhere): route focus-OUT,
        /// and — when `quick-terminal-autohide` is on — animate it back out of
        /// view (upstream `quick-terminal-autohide`, default true on macOS).
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            let controller = self.ivars().controller.clone();
            controller.tab_window_focus(QUICK_TERMINAL_TAB, false);
            controller.quick_terminal_autohide_on_resign();
        }

        /// Reflow on resize / backing-scale change, same as a normal window.
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            self.ivars()
                .controller
                .resync_tab_geometry(QUICK_TERMINAL_TAB);
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _notification: &NSNotification) {
            self.ivars()
                .controller
                .resync_tab_geometry(QUICK_TERMINAL_TAB);
        }
    }
);

impl QuickTermDelegate {
    pub(super) fn new(mtm: MainThreadMarker, controller: Controller) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QuickTermDelegateIvars { controller });
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_tab_can_go_to_the_left() {
        use WindowCloseTabFocus::{Left, Right};
        assert_eq!(tab_to_select(Left, 2, 2), Some(1));
        // Nothing is on the left, so AppKit takes the only neighbor.
        assert_eq!(tab_to_select(Left, 0, 0), None);
        // Closing another tab never changes the current one.
        assert_eq!(tab_to_select(Left, 0, 2), None);
        assert_eq!(tab_to_select(Right, 2, 2), None);
    }

    #[test]
    fn an_exception_does_not_end_the_app() {
        let text = NSString::from_str("a");
        let char_at = |index: usize| {
            // SAFETY: the signature is right, and an index out of range throws.
            let _: u16 = unsafe { msg_send![&text, characterAtIndex: index] };
        };
        assert!(without_exception("reading in range", || char_at(0)));
        assert!(!without_exception("reading out of range", || char_at(9)));
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn requested_sizes_have_a_minimum() {
        let size = |rows, columns| {
            let size = requested_size(ResizeWindow::Grid { rows, columns }, (15, 31), 2.0);
            (size.width, size.height)
        };
        assert_eq!(size(30, 100), (750.0, 465.0));
        // Rounded up, so that the last row fits.
        assert_eq!(size(31, 101), (758.0, 481.0));
        assert_eq!(size(0, 100), (750.0, 0.0));
        assert_eq!(size(1, 1), (300.0, 155.0));
    }

    #[test]
    fn a_resized_window_keeps_its_corner_and_stays_on_the_screen() {
        let screen = rect(0.0, 50.0, 1000.0, 800.0);
        let pane = NSSize::new(400.0, 300.0);
        // The title bar takes 28 points.
        let frame = rect(100.0, 400.0, 400.0, 328.0);
        let resize = |w, h| resized_frame(frame, screen, pane, NSSize::new(w, h));
        assert_eq!(resize(500.0, 200.0), rect(100.0, 500.0, 500.0, 228.0));
        assert_eq!(resize(0.0, 200.0), rect(100.0, 500.0, 400.0, 228.0));
        // It moves left and up when there is no room.
        assert_eq!(resize(950.0, 700.0), rect(50.0, 50.0, 950.0, 728.0));
        assert_eq!(resize(9000.0, 9000.0), screen);
    }
}
