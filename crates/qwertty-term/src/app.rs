//! The AppKit application host (chunk R5): `NSApplication` + `AppDelegate`, a
//! window/tab per terminal, the menu bar, and the main-thread pace loop that
//! pumps each tab's PTY and renders it.
//!
//! Object graph:
//!
//! - [`Controller`] (`Rc<RefCell<ControllerState>>`): the shared brain. Owns the
//!   [`TabRegistry`](crate::tabs::TabRegistry) and the per-tab [`Tab`] bundles,
//!   the config, and the input config. Menu actions and view keystrokes call
//!   into it. The controller itself is single-threaded (main thread), so
//!   `Rc`/`RefCell`. The terminal engine, however, is shared with the termio io
//!   threads as `Arc<Mutex<Engine>>` (M2 chunk E): the parse thread applies pty
//!   output behind that lock, and the main pace tick locks it to render + drain
//!   replies (the upstream `processOutput`-under-`renderer_state.mutex` design,
//!   see `docs/analysis/termio-hub.md` §3).
//! - [`Tab`]: one terminal — a shared [`Engine`](crate::engine::Engine) behind
//!   an `Arc<Mutex>`, a [`TabIo`](crate::termio::TabIo) (the real termio stack:
//!   rustix pty + two-stage read pipeline + mailbox writer loop), a render
//!   [`RenderEngine`](qwertty_term_renderer::engine::Engine), a
//!   [`FontGrid`](crate::font::FontGrid), a [`FontSize`](crate::font_size::FontSize),
//!   an owning `NSWindow` + [`TerminalView`](crate::view::TerminalView), and the
//!   current grid dims.
//! - [`AppDelegate`]: builds the menu, opens the first window, starts the pace
//!   timer, and (for smoke) schedules an auto-exit.
//!
//! Pacing: an `NSTimer` on the main run loop ticks ~every 16 ms (plan decision
//! 3, timer-first). The termio parse thread feeds each tab's engine off-thread
//! (behind the engine mutex); each tick locks the engine to render via
//! [`RenderEngine::draw_and_present`], drains engine reply bytes to the pty, and
//! handles child-exit events. AppKit owns `NSApplication.run`
//! (the appkit-input verdict), so the draw must run on the main thread — hence a
//! run-loop timer rather than the renderer's background-thread `TimerPacer`.
//! CVDisplayLink is a later swap-in behind this same tick shape (deferred; noted
//! in `docs/analysis/renderer-r5.md`).

#![cfg(target_os = "macos")]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply,
    NSBackingStoreType, NSColor, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSScreen,
    NSUserInterfaceItemIdentification, NSView, NSWindow, NSWindowDelegate, NSWindowLevel,
    NSWindowOcclusionState, NSWindowRestoration, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSCoder, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSRunLoop, NSRunLoopCommonModes, NSSize, NSString,
};
use objc2_quartz_core::CADisplayLink;
use objc2_quartz_core::{CALayer, CATransaction};

use crate::clipboard_prompt::{self, Action, Pane, Place};
use crate::engine::Engine;
use crate::font::{self, FontGrid};
use crate::font_size::FontSize;
use crate::geometry;
use crate::input::translate::{InputConfig, RawKeyEvent};
use crate::menu::{MenuAction, TopMenu};
use crate::program_clipboard::{Answer, ClipboardUse, Panes, ProgramClipboard, PromptId};
use crate::redraw::{self, Overlay, Redraw, Revision};
use crate::selection::{ScreenRange, SelectionColors, tint_selection};
use crate::splitkeys::SplitAction;
use crate::splits::{Direction, Sequential, SplitTree, SurfaceId};
use crate::tabkeys::TabAction;
use crate::tabs::{self, TabId, TabRegistry};
use crate::termio::{IoEvent, TabIo};
use crate::view::TerminalView;
use qwertty_term_renderer::engine::{Engine as RenderEngine, FrameOptions};
use qwertty_term_renderer::snapshot::FullSnapshot;
use qwertty_term_renderer::sync_output;
use qwertty_term_vt::clipboard::{
    ClipboardAccess, ClipboardRequest, ReadReply, ReadRequest, WriteReply, WriteRequest,
};
use qwertty_term_vt::stream::ResizeWindow;

macro_rules! tmux_trace {
    ($($arg:tt)*) => {
        if crate::app::tmux_trace_enabled() {
            eprintln!("qwertty-term[tmux-trace] {}", format!($($arg)*));
        }
    };
}

mod appearance;
mod clipboard;
mod close;
mod input;
mod quit;
mod render;
mod selection;
mod shortcuts;
mod smoke;
mod surface;
mod tmux;
mod windows;

use clipboard::{ClipboardEvents, SelectionCopy, url_at_cell};
use render::on_screen;
use smoke::SplitsSmokeState;
use surface::{Surface, lock_or_recover};
use tmux::{DisplaySource, TmuxNativeAction, TmuxReconcileEvent, tmux_session_of};
use windows::{
    POPUP_MENU_WINDOW_LEVEL, add_tab, apply_window_save_state_default, apply_window_theme,
    hide_window_buttons, make_quick_terminal_window, make_resize_overlay_field, make_window,
    place_window, run_window_slide, set_window_background, set_window_restorable, show_window,
    window_bg_matches,
};
pub use windows::{
    QuickTermDelegate, QuickTermDelegateIvars, QuickTerminalWindow, WindowDelegate,
    WindowDelegateIvars,
};

/// The initial window content size in points.
/// Whether to run without stealing the user's keyboard focus.
///
/// A normal terminal-launched run must claim focus (see the `activate` call in
/// `applicationDidFinishLaunching`) or hardware keystrokes never reach
/// `keyDown:`. Smokes don't need that: they drive the app with *synthetic*
/// events, so activating only yanks focus away from whatever the developer is
/// doing — which makes the GUI smokes hostile to run locally.
///
/// So: any `QWERTTY_TERM_SMOKE_*` run defaults to background (accessory
/// activation policy, no `activate`). `QWERTTY_TERM_BACKGROUND=0` forces the
/// normal foreground behaviour, and setting it to anything else forces
/// background for a non-smoke run.
fn background_mode() -> bool {
    match std::env::var("QWERTTY_TERM_BACKGROUND") {
        Ok(v) => v != "0",
        Err(_) => {
            std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("QWERTTY_TERM_SMOKE"))
        }
    }
}

/// Opt-in tmux control-mode diagnostics: set `QWERTTY_TERM_TMUX_TRACE=1` to log
/// the tab/session lifecycle (notifications received, reconcile ops, tab
/// open/close, teardown decisions). Off by default and costs one relaxed atomic
/// load when off, so it can live in release builds — tmux lifecycle bugs are
/// timing-dependent and only reproduce through real GUI interaction, where
/// attaching a debugger or a one-off build is impractical.
fn tmux_trace_enabled() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Ordering::Relaxed) {
        0 => {
            let on = std::env::var_os("QWERTTY_TERM_TMUX_TRACE").is_some();
            ON.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
        2 => true,
        _ => false,
    }
}

const INITIAL_WIDTH: f64 = 800.0;
const INITIAL_HEIGHT: f64 = 480.0;

/// A geometry snapshot of a tab's window used to diagnose (and regression-test)
/// the "spurious dark band under the titlebar" bug. All rects are in the
/// window's flipped-to-AppKit-native coordinate space as AppKit reports them
/// (`contentLayoutRect` and view `frame` are both bottom-left-origin window
/// coordinates); the fields we assert on are size and the top-edge gap, both
/// origin-independent, so the flip doesn't matter.
#[derive(Debug, Clone, Copy)]
pub struct WindowGeometry {
    /// Whether the window is part of a tab group whose tab bar is showing.
    pub tab_bar_visible: bool,
    /// Number of windows (tabs) in this window's tab group (1 if ungrouped).
    pub tab_count: usize,
    /// Whether the window has a (non-nil) `NSToolbar` — we never set one, so
    /// this should be false; a toolbar would inset content and expose a band.
    pub has_toolbar: bool,
    /// The window's `contentLayoutRect` size in points (the un-obscured content
    /// area — below the titlebar and any visible tab bar/toolbar).
    pub content_layout: NSSize,
    /// The terminal view's `frame` in window coordinates (origin + size).
    pub view_frame: NSRect,
    /// The `contentView`'s `frame` size (should equal the whole content area).
    pub content_view: NSSize,
    /// Total chrome height in points: the window frame height minus the standard
    /// content height for this style mask (`window.frame - contentRectForFrameRect`).
    /// A plain titled window is ~28pt; a value materially larger means AppKit is
    /// reserving extra chrome (an in-titlebar tab strip / accessory) that a
    /// content-flush terminal never gets to cover — the band's home when it
    /// lives in window chrome rather than the content area.
    pub chrome_height: f64,
    /// The host layer's `bounds` in points (should equal the view bounds).
    pub layer_bounds: NSSize,
    /// The presented surface's size in device pixels (`cols*cw × rows*ch`), i.e.
    /// the render target the grid produced.
    pub surface_px: (usize, usize),
    /// The layer's `contentsScale`.
    pub contents_scale: f64,
    /// Whether the window's background colour matches the terminal's default
    /// background — the fix that makes any sub-cell remainder strip seamless
    /// instead of chrome-grey. `false` means the band would show window chrome.
    pub bg_matches_terminal: bool,
    /// Whether the host layer's `contentsGravity` pins the surface to the visual
    /// top (`kCAGravityBottomLeft` under the view's flipped geometry) — the fix
    /// that moves the sub-cell remainder from a top band to the bottom edge.
    pub gravity_pins_visual_top: bool,
}

impl WindowGeometry {
    /// Probe `window`/`view` for the geometry fields. `surface_px` is the tab's
    /// current render-target pixel size (the caller has the tab; the window/view
    /// don't expose the grid). `default_bg` is the terminal's background colour
    /// (to confirm the window background was painted to match). The backing scale
    /// is read from the layer's `contentsScale`.
    fn probe(
        window: &NSWindow,
        view: &TerminalView,
        surface_px: (usize, usize),
        default_bg: (u8, u8, u8),
    ) -> Self {
        let (tab_bar_visible, tab_count) = match window.tabGroup() {
            Some(group) => (group.isTabBarVisible(), group.windows().count()),
            None => (false, 1),
        };
        let has_toolbar = window.toolbar().is_some();
        let content_layout = window.contentLayoutRect().size;
        let view_frame = view.frame();
        let content_view = window
            .contentView()
            .map(|cv| cv.frame().size)
            .unwrap_or(NSSize::new(0.0, 0.0));
        let window_frame = window.frame();
        let style_content = window.contentRectForFrameRect(window_frame);
        let chrome_height = window_frame.size.height - style_content.size.height;
        let layer = view.host_layer().as_layer();
        let layer_bounds = layer.bounds().size;
        let contents_scale = layer.contentsScale();
        let bg_matches_terminal = window_bg_matches(window, default_bg);
        let gravity_pins_visual_top = view.surface_pinned_to_top();
        WindowGeometry {
            tab_bar_visible,
            tab_count,
            has_toolbar,
            content_layout,
            view_frame,
            content_view,
            chrome_height,
            layer_bounds,
            surface_px,
            contents_scale,
            bg_matches_terminal,
            gravity_pins_visual_top,
        }
    }

    /// The vertical shortfall in points between the layer (view) height and the
    /// surface height mapped back to points (`surface_h / scale`) — the floor-
    /// division remainder of the grid fit: the strip of layer the surface does
    /// not cover. With `kCAGravityTopLeft` in a *flipped* view this exposed strip
    /// lands at the **top** of the terminal, which is the reported dark band that
    /// lives in *our surface layer*, not window chrome. A correct fit rounds the
    /// view/layer down to a whole number of cells so this is ~0.
    pub fn surface_gap_points(&self) -> f64 {
        let scale = if self.contents_scale > 0.0 {
            self.contents_scale
        } else {
            1.0
        };
        let surface_h_pt = self.surface_px.1 as f64 / scale;
        (self.layer_bounds.height - surface_h_pt).max(0.0)
    }

    /// The vertical gap (in points) between the top of the un-obscured content
    /// area and the top of the terminal view — the height of any exposed
    /// window-chrome band above the terminal. `contentLayoutRect` and the view
    /// frame share the window's bottom-left origin, so the view's top edge is
    /// `view_frame.origin.y + view_frame.size.height` and the content area's top
    /// edge is `content_view_height` (the full content view spans the layout
    /// height when it fills). We compute the band as the difference between the
    /// un-obscured content height and the view height plus the view's bottom
    /// inset — i.e. how much content-area height the view fails to cover.
    pub fn top_band_points(&self) -> f64 {
        // The view should fill the content-layout height. Any shortfall (the
        // content area is taller than the view, or the view is pushed down) is
        // exposed chrome. Bottom inset + top shortfall both count.
        let uncovered = self.content_layout.height - self.view_frame.size.height;
        uncovered.max(0.0)
    }

    /// Log the snapshot to stderr with a label (the smoke diagnostic dump).
    pub fn log(&self, label: &str) {
        eprintln!(
            "GEOMETRY[{label}]: tab_bar_visible={} tab_count={} has_toolbar={} \
             content_layout={:.1}x{:.1} content_view={:.1}x{:.1} \
             view_frame=({:.1},{:.1} {:.1}x{:.1}) chrome_height={:.1}pt \
             layer_bounds={:.1}x{:.1} surface_px={}x{} scale={:.1} \
             surface_gap={:.2}pt top_band={:.1}pt bg_matches_terminal={} \
             gravity_pins_visual_top={}",
            self.tab_bar_visible,
            self.tab_count,
            self.has_toolbar,
            self.content_layout.width,
            self.content_layout.height,
            self.content_view.width,
            self.content_view.height,
            self.view_frame.origin.x,
            self.view_frame.origin.y,
            self.view_frame.size.width,
            self.view_frame.size.height,
            self.chrome_height,
            self.layer_bounds.width,
            self.layer_bounds.height,
            self.surface_px.0,
            self.surface_px.1,
            self.contents_scale,
            self.surface_gap_points(),
            self.top_band_points(),
            self.bg_matches_terminal,
            self.gravity_pins_visual_top,
        );
    }
}

/// One terminal tab: a window hosting a split tree of [`Surface`]s inside a
/// [`SplitContainer`]. A single-leaf tree is the one-pane tab (behaviourally
/// identical to the pre-splits `Tab`).
struct Tab {
    /// The split tree (pure model): which surfaces exist, how they're arranged,
    /// and which one is focused.
    tree: crate::splits::SplitTree,
    /// The pane bundles, keyed by the tree's leaf ids.
    surfaces: HashMap<crate::splits::SurfaceId, Surface>,
    /// The owning window (one NSWindow per tab; macOS groups them as tabs).
    window: Retained<NSWindow>,
    /// The flipped container hosting the pane views + divider strips.
    container: Retained<crate::splitview::SplitContainer>,
    /// The live divider strip views (rebuilt on every layout).
    dividers: Vec<Retained<crate::splitview::SplitDivider>>,
    /// The window's delegate (keeps the controller's active tab in sync).
    _window_delegate: Retained<WindowDelegate>,
    /// Next surface id to mint within this tab.
    next_surface: u64,
    /// When this tab was created — the 500ms title-fallback grace period is
    /// measured from here (upstream `SurfaceView_AppKit.swift:286-291`: a
    /// timer shows the ghost emoji if no OSC title arrives within 0.5s).
    created: std::time::Instant,
    /// The window title last applied, so the per-tick title poll only calls
    /// `setTitle` on a real change (upstream coalesces rapid changes with a
    /// 75ms timer — `SurfaceView_AppKit.swift:601-618`; the ~16ms poll plus
    /// set-on-change achieves the same no-flicker outcome). `RefCell` because
    /// [`Tab::update_window_title`] takes `&self` from the tick loop.
    last_title: RefCell<String>,
    /// The window subtitle last applied (`window-subtitle`), so the per-tick
    /// poll only calls `setSubtitle` on a real change. Empty when the policy is
    /// `Disabled` or the cwd is unknown.
    last_subtitle: RefCell<String>,
    /// Whether a bell is currently indicated on this tab's title (a pane rang
    /// since the tab was last focused). Drives the 🔔 title prefix (upstream
    /// `bell-features = title`); cleared when the tab becomes key. `Cell` for
    /// the `&self` tick/title accessors.
    bell_ringing: Cell<bool>,
    /// The lazily-created resize-overlay HUD (`cols ⨯ rows`) shown over this
    /// window during a live resize. `None` until the first time it's shown.
    resize_overlay: RefCell<Option<Retained<objc2_app_kit::NSTextField>>>,
    /// When the resize overlay auto-hides if no further resize arrives (upstream
    /// 750ms). `None` when the overlay is hidden. `Cell` for the `&self` tick.
    resize_overlay_deadline: Cell<Option<std::time::Instant>>,
}

impl Tab {
    /// Mint a fresh surface id for this tab.
    fn mint_surface_id(&mut self) -> crate::splits::SurfaceId {
        let id = crate::splits::SurfaceId(self.next_surface);
        self.next_surface += 1;
        id
    }

    /// Show the resize-overlay HUD with `cols ⨯ rows`, positioned per
    /// `resize-overlay-position`, and (re)arm its auto-hide deadline. Lazily
    /// creates the `NSTextField` on first use and adds it over the window's
    /// content view.
    fn show_resize_overlay(
        &self,
        mtm: MainThreadMarker,
        cols: usize,
        rows: usize,
        position: crate::resize_overlay::ResizeOverlayPosition,
        now: std::time::Instant,
        duration: std::time::Duration,
    ) {
        let Some(content) = self.window.contentView() else {
            return;
        };
        let mut slot = self.resize_overlay.borrow_mut();
        let field = slot.get_or_insert_with(|| {
            let f = make_resize_overlay_field(mtm);
            content.addSubview(&f);
            f
        });
        field.setStringValue(&NSString::from_str(&crate::resize_overlay::overlay_text(
            cols, rows,
        )));
        field.sizeToFit();
        // Pad the fit size for a HUD look; center the text within.
        let fit = field.frame().size;
        let hud = (fit.width + 20.0, fit.height + 10.0);
        let container = content.frame().size;
        let (x, y) = position.origin((container.width, container.height), hud);
        field.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(hud.0, hud.1)));
        field.setHidden(false);
        self.resize_overlay_deadline.set(Some(now + duration));
    }

    /// Hide the resize overlay if its auto-hide deadline has passed.
    fn tick_resize_overlay(&self, now: std::time::Instant) {
        if let Some(deadline) = self.resize_overlay_deadline.get()
            && now >= deadline
        {
            if let Some(field) = self.resize_overlay.borrow().as_ref() {
                field.setHidden(true);
            }
            self.resize_overlay_deadline.set(None);
        }
    }

    /// The resize overlay's current text while it is shown (deadline in the
    /// future), else `None` (smoke/test).
    fn resize_overlay_text(&self) -> Option<String> {
        self.resize_overlay_deadline.get()?;
        self.resize_overlay
            .borrow()
            .as_ref()
            .filter(|f| !f.isHidden())
            .map(|f| f.stringValue().to_string())
    }

    /// The focused surface's bundle.
    fn focused_surface(&self) -> Option<&Surface> {
        self.surfaces.get(&self.tree.focused())
    }

    /// Re-lay-out the panes for the container's current bounds: recompute each
    /// leaf's pixel rect from the tree, set the pane view frames, rebuild the
    /// divider strips, and reflow each surface's grid to its new rect. Called on
    /// creation, split, close, window resize, and divider drag. `scale` is the
    /// window's backing scale (points→pixels).
    fn relayout(
        &mut self,
        controller_ptr: *const Controller,
        tab_id: TabId,
        mtm: MainThreadMarker,
    ) {
        let scale = self.window.backingScaleFactor();
        let bounds = self.container.bounds();
        // Work in device pixels so grid math matches the single-pane path.
        let container_px = crate::splits::Rect::new(
            0.0,
            0.0,
            bounds.size.width * scale,
            bounds.size.height * scale,
        );
        let divider_px = (DIVIDER_THICKNESS_PT * scale).round();
        let layout = self.tree.layout(container_px, divider_px);

        // Position each pane view + reflow its grid. When a pane is zoomed, the
        // layout contains only that one pane; every other pane must be hidden so
        // it doesn't show through the zoomed pane (the zoomed pane covers the
        // whole container). Hiding is toggled per surface each layout so an
        // unzoom re-shows them all.
        for (id, surface) in self.surfaces.iter_mut() {
            if let Some(rect) = layout.panes.get(id) {
                surface.scale = scale;
                surface.rect = *rect;
                let frame = crate::splitview::ns_rect_from_tree(*rect, scale);
                surface.view.setFrame(frame);
                surface.view.setHidden(false);
                surface.reflow();
            } else {
                // Not in the current layout (a non-zoomed pane while another is
                // zoomed): hide it. It keeps its grid/io so an unzoom restores it
                // instantly; it simply isn't drawn.
                surface.view.setHidden(true);
            }
        }

        // Rebuild divider strips (cheap; count is small).
        for d in self.dividers.drain(..) {
            d.removeFromSuperview();
        }
        for div in &layout.dividers {
            let frame = crate::splitview::ns_rect_from_tree(div.rect, scale);
            let view = crate::splitview::SplitDivider::new(
                mtm,
                controller_ptr,
                tab_id,
                div.path.clone(),
                div.axis,
                frame,
            );
            self.container.addSubview(&view);
            self.dividers.push(view);
        }
        // A changed divider layout invalidates cursor rects.
        self.window.invalidateCursorRectsForView(&self.container);
    }

    /// Reflect the *focused* pane's title (+ password marker) in the window
    /// title — with native tabs, the window title is also the tab's label.
    ///
    /// Title semantics mirror upstream's macOS surface view: the title is
    /// whatever OSC 0/2 set; if none arrives within a 500ms grace period the
    /// ghost emoji is shown (`SurfaceView_AppKit.swift:286-291` — with shell
    /// integration the shell sets a real title almost immediately, so the
    /// ghost only shows for bare shells). During the grace period the app
    /// name holds the spot (a macOS window needs *some* title before first
    /// draw). `setTitle` is only called when the computed title actually
    /// changes (see [`Tab::last_title`]).
    fn update_window_title(&self, password: bool, forced: Option<&str>) {
        let osc_title = self.focused_surface().and_then(|s| s.engine().title());
        let grace_elapsed = self.created.elapsed() >= std::time::Duration::from_millis(500);
        let title = compose_window_title(
            forced,
            osc_title.as_deref(),
            grace_elapsed,
            self.bell_ringing.get(),
            password,
        );
        if *self.last_title.borrow() == title {
            return;
        }
        self.window.setTitle(&NSString::from_str(&title));
        *self.last_title.borrow_mut() = title;
    }

    /// Reflect `window-subtitle` in the window subtitle (shown under the title,
    /// and in the tab tooltip, on macOS). `WorkingDirectory` tracks the focused
    /// pane's cwd; `Disabled` clears it. Upstream ships this on GTK only
    /// (`Config.zig:2109`); macOS's `NSWindow.subtitle` gives the same surface
    /// natively. Set-on-change, like the title, so the ~16ms poll doesn't churn.
    fn update_window_subtitle(&self, policy: crate::config::WindowSubtitle) {
        let subtitle = match policy {
            crate::config::WindowSubtitle::Disabled => String::new(),
            crate::config::WindowSubtitle::WorkingDirectory => self
                .focused_surface()
                .and_then(|s| s.engine().pwd())
                .unwrap_or_default(),
        };
        if *self.last_subtitle.borrow() == subtitle {
            return;
        }
        self.window.setSubtitle(&NSString::from_str(&subtitle));
        *self.last_subtitle.borrow_mut() = subtitle;
    }

    /// Clear this tab's bell title indicator (called when the tab becomes key /
    /// focused — upstream clears the bell once the user looks at the surface).
    fn clear_bell(&self) {
        self.bell_ringing.set(false);
    }
}

/// The divider strip thickness in points.
const DIVIDER_THICKNESS_PT: f64 = 4.0;

/// Shared, main-thread controller state.
pub struct ControllerState {
    registry: TabRegistry,
    tabs: HashMap<TabId, Tab>,
    /// `macos-option-as-alt`. Unset, the keyboard layout decides at each key.
    option_as_alt: Option<qwertty_term_input::key_mods::OptionAsAlt>,
    font_family: Option<String>,
    default_font_size: f32,
    /// The user's `adjust-*` font-metric nudges, applied to every surface's font
    /// grid at build time (`config.metric_modifiers()`).
    metric_modifiers: qwertty_term_font::metrics::ModifierSet,
    /// A fixed window/tab title override (`title`); when `Some`, it wins over the
    /// program's OSC 0/2 title for every tab (see [`compose_window_title`]).
    forced_title: Option<String>,
    mtm: MainThreadMarker,
    /// The engine startup colors resolved from `config.theme` (palette +
    /// default fg/bg/cursor), applied to every new tab's engine. Falls back
    /// to `qwertty-term-vt`'s built-in default `Colors` if no theme is configured
    /// or it fails to load (a warning is printed to stderr in that case; see
    /// `crate::theme::load_theme`).
    startup_colors: qwertty_term_vt::terminal::Colors,
    /// Selection highlight colors resolved from the same theme (explicit
    /// `selection-background`/`selection-foreground` if the theme set them,
    /// else a plain inverse-video swap).
    selection_colors: SelectionColors,
    /// Where selected text is copied (`copy-on-select`).
    copy_on_select: crate::config::CopyOnSelect,
    /// The click-repeat interval for double/triple-click detection: the
    /// `click-repeat-interval` config value if set, else the OS double-click
    /// interval, falling back to upstream's 500ms default
    /// (`click-repeat-interval`, `Config.zig:4673` + `os/mouse.zig`).
    mouse_interval: std::time::Duration,
    /// Word-boundary codepoints for double/triple-click word selection
    /// (`selection-word-chars` config, or the built-in default set). Shared into
    /// each surface at build time. `Arc<[u32]>` so panes share one allocation.
    word_boundaries: std::sync::Arc<[u32]>,
    /// Whether the terminal program may capture shift during mouse reporting
    /// (`mouse-shift-capture`) — combined with each pane's runtime XTSHIFTESCAPE
    /// flag to decide whether shift overrides reporting for selection.
    mouse_shift_capture: crate::config::MouseShiftCapture,
    /// Wheel-scroll multipliers (`mouse-scroll-multiplier` config), clamped to
    /// upstream's valid range.
    scroll_multiplier: crate::scroll::ScrollMultiplier,
    /// User keybindings parsed from `config.keybind` at startup into the ported
    /// `Binding.zig` [`Set`](qwertty_term_input::binding::Set), layered over the
    /// default keymap. Resolved in the key path BEFORE the encoder: chord actions
    /// (tab/split/search) via `perform_keybind_chord`, byte actions (`text:`/
    /// `esc:`/`csi:`) via `crate::keybind::resolve_text_bytes`, and `>`-sequences
    /// via `key_sequence` below.
    keybinds: qwertty_term_input::binding::Set,
    /// In-progress leader-key sequence: the leader triggers pressed so far (e.g.
    /// `[ctrl+a]` after pressing `ctrl+a` of a `ctrl+a>c` binding). `None` when
    /// not mid-sequence. The next key is resolved against this path into
    /// [`Self::keybinds`] (see `handle_key_sequence`).
    key_sequence: Option<Vec<qwertty_term_input::binding::Trigger>>,
    /// Unfocused-split dimming overlay alpha (`1 - unfocused-split-opacity`,
    /// clamped). 0 disables dimming (opacity 1.0). Applied to unfocused panes of
    /// multi-pane tabs only.
    unfocused_dim_alpha: f64,
    /// The configured `unfocused-split-fill` color, if any. When `None`, each
    /// surface dims toward its own terminal background (upstream default).
    unfocused_dim_fill: Option<qwertty_term_vt::color::Rgb>,
    /// The quick-terminal (dropdown) state, lazily created on first toggle.
    /// Its window + single surface live in [`Self::tabs`] under the reserved
    /// [`QUICK_TERMINAL_TAB`] id (so input routing + the pace-tick pump/render
    /// work unchanged), while it stays out of [`Self::registry`] (so tab
    /// navigation, the tab bar, and `tab_count` all exclude it). See
    /// [`Controller::toggle_quick_terminal`].
    quick_terminal: Option<QuickTerminal>,
    /// Quick-terminal config, resolved once at startup (position/size/
    /// animation-duration/autohide).
    quick_terminal_config: QuickTerminalConfig,
    /// Which `bell-features` fire on a terminal BEL (see [`crate::bell`]).
    bell_features: crate::bell::BellFeatures,
    /// What a right-click does (`right-click-action`, default context menu).
    right_click_action: crate::context_menu::RightClickAction,
    /// Whether to hide the mouse cursor while typing (`mouse-hide-while-typing`).
    mouse_hide_while_typing: bool,
    /// Whether hovering a pane focuses it (`focus-follows-mouse`).
    focus_follows_mouse: bool,
    /// What a middle-click does (`middle-click-action`).
    middle_click_action: crate::config::MiddleClickAction,
    /// Paste-protection settings (`clipboard-paste-protection` + `-bracketed-safe`).
    paste_protection: crate::paste::PasteProtection,
    /// Whether OSC 8 links work (`link-osc8`).
    link_osc8: bool,
    /// What programs may do with the clipboard, and the prompt about it.
    program_clipboard: ProgramClipboard,
    /// Trim trailing whitespace from copied lines (`clipboard-trim-trailing-spaces`).
    clipboard_trim_trailing_spaces: bool,
    /// Clear the selection when the user types (`selection-clear-on-typing`).
    selection_clear_on_typing: bool,
    /// Clear the selection after an explicit copy (`selection-clear-on-copy`);
    /// does not apply to copy-on-select.
    selection_clear_on_copy: bool,
    /// Smoke/test override for the unsafe-paste confirmation: `Some(answer)`
    /// short-circuits the modal alert (which a headless smoke can't drive).
    /// `None` in normal operation. See [`Controller::set_paste_confirm_hook`].
    paste_confirm_hook: Option<bool>,
    /// Smoke/test override for opening links: when `Some`, clicked link targets are recorded here
    /// instead of being opened. See [`Controller::set_link_recording`].
    recorded_links: Option<Vec<String>>,
    /// Whether to quit the app after the last window/surface closes
    /// (`quit-after-last-window-closed`, default false on macOS).
    quit_after_last_window_closed: bool,
    /// Configured initial window size in `(cols, rows)`, applied to the first
    /// window only (`window-width`/`-height`).
    initial_window_cells: Option<(u32, u32)>,
    /// Configured initial window position in `(x, y)` pixels, applied to the
    /// first window only (`window-position-x`/`-y`).
    initial_window_position: Option<(i32, i32)>,
    /// Set once the first window has been created, so the initial-geometry
    /// config applies only to it (not to later Cmd-N windows).
    first_window_placed: Cell<bool>,
    /// Whether apps may post OSC 9 / OSC 777 desktop notifications
    /// (`desktop-notifications`). When false, drained notifications are dropped
    /// before delivery (core-level gate, matching upstream).
    desktop_notifications: bool,
    /// Rate limiter shared across all surfaces (1/sec global + 5s identical
    /// dedup), matching upstream's core notification throttle. `RefCell` so it
    /// can be updated on the pace tick through the shared immutable borrow.
    notification_throttle: RefCell<crate::notify::NotificationThrottle>,
    /// The last desktop notification actually delivered (post-throttle), for
    /// the windowed smoke to observe. `None` until one is delivered.
    last_delivered_notification: RefCell<Option<(String, String)>>,
    /// `notify-on-command-finish` mode (never/unfocused/always). Default
    /// `Never` (the feature is off unless configured).
    notify_on_command_finish: crate::notify::NotifyOnCommandFinish,
    /// Which effects fire on command finish (`bell`/`notify`).
    notify_on_command_finish_action: crate::notify::CommandFinishAction,
    /// Minimum command duration before a finish notifies.
    notify_on_command_finish_after: std::time::Duration,
    /// Whether to show the in-surface OSC 9;4 progress bar (`progress-style`).
    progress_style: bool,
    /// When to confirm before closing a surface with a running process
    /// (`confirm-close-surface`).
    confirm_close_surface: crate::config::ConfirmCloseSurface,
    /// Whether macOS restores windows across quit/relaunch (`window-save-state`);
    /// drives each window's `isRestorable`.
    window_save_state: crate::config::WindowSaveState,
    /// Smoke/test override for the close-confirmation modal: `Some(answer)`
    /// short-circuits the alert (which a headless smoke can't drive). `None` in
    /// normal operation. See [`Controller::set_close_confirm_hook`].
    close_confirm_hook: Option<bool>,
    /// When to show the resize overlay (`resize-overlay`).
    resize_overlay_mode: crate::resize_overlay::ResizeOverlayMode,
    /// Where the resize overlay sits (`resize-overlay-position`).
    resize_overlay_position: crate::resize_overlay::ResizeOverlayPosition,
    /// How long the resize overlay lingers after the last resize
    /// (`resize-overlay-duration`).
    resize_overlay_duration: std::time::Duration,
    /// The window subtitle policy (`window-subtitle`): when
    /// `WorkingDirectory`, each window's `NSWindow.subtitle` tracks the focused
    /// surface's cwd.
    window_subtitle: crate::config::WindowSubtitle,
    /// Where a new tab opens relative to the current one
    /// (`window-new-tab-position`): `Current` (after the active tab) or `End`.
    window_new_tab_position: crate::config::WindowNewTabPosition,
    /// The tab bar visibility policy (`window-show-tab-bar`); drives each new
    /// window's `NSWindowTabbingMode`.
    window_show_tab_bar: crate::config::WindowShowTabBar,
    /// Resize windows in whole-cell increments (`window-step-resize`); sets each
    /// window's `contentResizeIncrements` to the focused cell size.
    window_step_resize: bool,
    /// Whether windows cast a drop shadow (`macos-window-shadow`).
    macos_window_shadow: bool,
    /// The traffic-light button policy (`macos-window-buttons`).
    macos_window_buttons: crate::config::MacWindowButtons,
    /// The window appearance theme (`window-theme`); drives each window's
    /// `NSAppearance` (light/dark, `auto` by background luminosity, or `None`
    /// to follow the system).
    window_theme: crate::config::WindowTheme,
    /// The theme chosen with `set_window_theme`, which counts before `window_theme`.
    session_window_theme: Option<crate::config::WindowTheme>,
    /// Which tab to show after closing the current one (`window-close-tab-focus`).
    window_close_tab_focus: crate::config::WindowCloseTabFocus,
    /// Whether the system is in light or dark mode, for `window-theme = system`.
    system_color_scheme: qwertty_term_vt::stream::ColorScheme,
    /// Whether to answer the `CSI 21 t` window-title report query
    /// (`title-report`, default false). Applied to every surface's vt handler
    /// on build + reload (the engine defaults it on for lib parity).
    title_report: bool,
    /// The ENQ (`0x05`) answerback bytes (`enquiry-response`, empty = silent).
    /// Applied to every surface's vt handler on build + reload.
    enquiry_response: Vec<u8>,
    /// The OSC 4/10/11 color-query reply format (`osc-color-report-format`).
    /// Applied to every surface's vt handler on build + reload.
    osc_color_report_format: qwertty_term_vt::stream::OscColorReportFormat,
    /// The per-screen image-storage byte limit (`image-storage-limit`, `0`
    /// disables image protocols). Applied to every surface's terminal on
    /// build + reload.
    image_storage_limit: usize,
    /// How much scrollback a surface keeps (`scrollback-limit-*`). Applied at
    /// surface construction; a reload only affects new surfaces (upstream).
    scrollback_limits: crate::config::ScrollbackLimits,
    /// Whether KAM (ANSI mode 2) may suppress keyboard input (`vt-kam-allowed`,
    /// default false). When true and the program has enabled KAM, keyboard
    /// input to the pty is dropped (upstream `Surface.zig:2699`).
    vt_kam_allowed: bool,
    /// Whether to compress the scrollback of quiet panes (`scrollback-compression`).
    scrollback_compression: bool,
    /// Whether programs may resize the window (`vt-window-resize-allowed`).
    vt_window_resize_allowed: bool,
    /// tmux control-mode native tabs (ADR 006 slice 5b-native). For each control
    /// surface running `tmux -CC` (keyed by its `(TabId, SurfaceId)`), maps each
    /// tmux **window id** to the native [`TabId`] mirroring it (tmux window →
    /// native tab; its panes are the tab's display-only split surfaces). Entries
    /// are created as windows appear, removed on `RemoveTab`, and the whole
    /// session's tabs are torn down on control-mode `Exit`.
    tmux_tabs: HashMap<(TabId, SurfaceId), HashMap<usize, TabId>>,
    /// Control-surface tabs whose window is currently hidden because their
    /// `tmux -CC` session is live (ADR 006 slice 5d polish, mirroring upstream:
    /// once control mode owns the screen the user should see only the tmux
    /// window tabs, not the raw `tmux -CC` control surface). Hidden when the
    /// session's first native tab is created; the window is restored (and this
    /// entry cleared) on control-mode exit. The control surface keeps being
    /// pumped while hidden — it still drives the in-band control protocol.
    tmux_hidden_controls: std::collections::HashSet<TabId>,
}

/// The subset of VT config toggles applied to a surface's engine (the setters
/// at build + reload, plus the construction-only scrollback limit). Bundled so
/// [`Controller::build_surface`] and [`Controller::reload_config`] apply them
/// identically. Mirrors the per-key seams the `qwertty-term-vt` engine exposes.
#[derive(Clone)]
struct VtToggles {
    title_report: bool,
    enquiry_response: Vec<u8>,
    osc_color_report_format: qwertty_term_vt::stream::OscColorReportFormat,
    /// Light or dark, for programs that ask.
    color_scheme: qwertty_term_vt::stream::ColorScheme,
    image_storage_limit: usize,
    /// What programs may ask of the clipboard, and the most bytes in one write.
    clipboard: (ClipboardAccess, Option<usize>),
    scrollback_limits: crate::config::ScrollbackLimits,
}

impl VtToggles {
    /// Apply the live setters (everything except the construction-only
    /// scrollback limit) to `engine`. Called on the freshly built engine and
    /// on every existing engine during `reload_config`.
    fn apply(&self, engine: &mut Engine) {
        engine.set_title_reporting(self.title_report);
        engine.set_enquiry_response(&self.enquiry_response);
        engine.set_osc_color_report_format(self.osc_color_report_format);
        engine.set_color_scheme(self.color_scheme);
        engine.set_kitty_graphics_size_limit(self.image_storage_limit);
        let (access, write_limit) = self.clipboard;
        engine.set_clipboard_access(access, write_limit);
    }
}

/// The reserved [`TabId`] for the quick-terminal surface. Uses the top of the
/// id space so it never collides with a registry-minted tab id.
const QUICK_TERMINAL_TAB: TabId = TabId(u64::MAX);

/// Resolved quick-terminal configuration (see [`crate::config`] +
/// [`crate::quickterm`]).
#[derive(Debug, Clone, Copy)]
struct QuickTerminalConfig {
    position: crate::quickterm::Position,
    size: crate::quickterm::Size,
    animation_duration: f64,
    autohide: bool,
}

/// Live quick-terminal state. The window + surface are in the controller's
/// `tabs` map under [`QUICK_TERMINAL_TAB`]; this tracks only what's specific to
/// the dropdown: whether it's currently shown, and the delegate (kept alive).
struct QuickTerminal {
    /// Whether the dropdown is currently animated in (visible).
    visible: bool,
    /// The window delegate (autohide on resign-key); stored to keep it alive.
    _delegate: Retained<QuickTermDelegate>,
}

/// The controller handle passed to views and menu targets.
#[derive(Clone)]
pub struct Controller(Rc<RefCell<ControllerState>>);

/// Resolve the engine startup [`Colors`](qwertty_term_vt::terminal::Colors) and
/// selection-highlight colors implied by `config`: the theme's palette + fg/bg/
/// cursor, with the user's `cursor-color` override (if set) applied on top of the
/// theme cursor. Shared by [`Controller::new`] and
/// [`Controller::reload_config`] so both derive colors identically. Mirrors the
/// reference spike's `WindowTerminal::new` theme lookup
/// (`crates/spike/src/window/mod.rs`).
/// Compose the window/tab title string. A configured `title` (`forced`)
/// overrides the program-set `osc_title` entirely (upstream `title` semantics:
/// OSC 0/2 changes are ignored while it is set). With neither, the ghost-emoji
/// fallback holds the spot once the 500ms startup grace has elapsed, else the
/// app name. The bell prefix (`bell-features = title`) and password-lock suffix
/// are applied on top of whichever base was chosen.
fn compose_window_title(
    forced: Option<&str>,
    osc_title: Option<&str>,
    grace_elapsed: bool,
    bell: bool,
    password: bool,
) -> String {
    let base = forced
        .or(osc_title)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if grace_elapsed {
                "👻".to_string()
            } else {
                "qwertty-term".to_string()
            }
        });
    let base = if bell { format!("🔔 {base}") } else { base };
    if password {
        format!("{base} 🔒")
    } else {
        base
    }
}

/// Write `text` to a uniquely-named temp file (`qwertty-term-<kind>-<pid>-<n>.txt`)
/// and return its path, or `None` on an IO error (logged). Backs the
/// `write_*_file` keybind actions. A process-lifetime counter keeps the name
/// unique without a random dependency.
fn write_temp_text_file(text: &str, kind: &str) -> Option<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "qwertty-term-{kind}-{}-{n}.txt",
        std::process::id()
    ));
    match std::fs::write(&path, text) {
        Ok(()) => Some(path),
        Err(err) => {
            eprintln!(
                "write_temp_text_file: cannot write {}: {err}",
                path.display()
            );
            None
        }
    }
}

fn resolve_colors(
    config: &crate::config::Config,
) -> (qwertty_term_vt::terminal::Colors, SelectionColors) {
    let theme = config.theme.as_deref().and_then(crate::theme::load_theme);
    let mut startup_colors = theme
        .as_ref()
        .map(crate::theme::ThemeColors::to_colors)
        .unwrap_or_default();
    // `cursor-color`/`background`/`foreground` override the theme's values; a
    // running program's OSC 10/11/12 still wins later through the same
    // dynamic-color path.
    if let Some(cursor) = config.cursor_color() {
        startup_colors.cursor.set(cursor);
    }
    if let Some(bg) = config.background() {
        startup_colors.background.set(bg);
    }
    if let Some(fg) = config.foreground() {
        startup_colors.foreground.set(fg);
    }
    // Per-index `palette` overrides sit on top of the theme's palette; OSC 4
    // from the program still overrides at runtime through the dynamic palette.
    for (idx, rgb) in config.palette_overrides() {
        startup_colors.palette.set(idx, rgb);
    }
    // Selection colors: a config `selection-*` overrides the theme's, per
    // channel. Explicit only when both resolve; otherwise invert the cell.
    let sel_bg = config
        .selection_background()
        .or_else(|| theme.as_ref().and_then(|t| t.selection_background));
    let sel_fg = config
        .selection_foreground()
        .or_else(|| theme.as_ref().and_then(|t| t.selection_foreground));
    let selection_colors = match (sel_bg, sel_fg) {
        (Some(bg), Some(fg)) => SelectionColors::Explicit { bg, fg },
        _ => SelectionColors::Inverse,
    };
    (startup_colors, selection_colors)
}

impl Controller {
    /// Build a controller from loaded config.
    pub fn new(config: &crate::config::Config, mtm: MainThreadMarker) -> Self {
        let default_font_size = config
            .font_size
            .unwrap_or(crate::font_size::DEFAULT_FONT_SIZE);

        // `window-save-state` drives macOS's `NSQuitAlwaysKeepsWindows` default
        // (read by AppKit at quit): `never` → false, `always` → true, `default`
        // → remove the override so the system "Close windows when quitting an
        // app" setting applies. Port of upstream AppDelegate.applicationWill…
        apply_window_save_state_default(config.window_save_state());

        let (startup_colors, selection_colors) = resolve_colors(config);

        Controller(Rc::new(RefCell::new(ControllerState {
            registry: TabRegistry::new(),
            tabs: HashMap::new(),
            option_as_alt: config.macos_option_as_alt(),
            font_family: config.font_family.clone(),
            default_font_size,
            metric_modifiers: config.metric_modifiers(),
            forced_title: config.forced_title().map(str::to_owned),
            mtm,
            startup_colors,
            selection_colors,
            copy_on_select: config.copy_on_select,
            mouse_interval: config
                .click_repeat_interval()
                .unwrap_or_else(crate::gesture::click_interval),
            word_boundaries: config
                .selection_word_chars_codepoints()
                .map(std::sync::Arc::from)
                .unwrap_or_else(|| {
                    std::sync::Arc::from(
                        qwertty_term_vt::screen::DEFAULT_WORD_BOUNDARIES.as_slice(),
                    )
                }),
            mouse_shift_capture: config.mouse_shift_capture(),
            scroll_multiplier: crate::scroll::ScrollMultiplier {
                precision: config.mouse_scroll_multiplier.precision,
                discrete: config.mouse_scroll_multiplier.discrete,
            }
            .clamped(),
            keybinds: crate::keybind::build_set(&config.keybind),
            key_sequence: None,
            // Overlay alpha = 1 - opacity (upstream `SurfaceView.swift` getter),
            // opacity clamped to [0.15, 1.0]. Opacity 1.0 → alpha 0 → no dimming.
            unfocused_dim_alpha: 1.0 - config.unfocused_split_opacity(),
            unfocused_dim_fill: config.unfocused_split_fill(),
            quick_terminal: None,
            quick_terminal_config: QuickTerminalConfig {
                position: config.quick_terminal_position(),
                size: config.quick_terminal_size(),
                animation_duration: config.quick_terminal_animation_duration,
                autohide: config.quick_terminal_autohide,
            },
            bell_features: config.bell_features(),
            right_click_action: config.right_click_action(),
            mouse_hide_while_typing: config.mouse_hide_while_typing,
            focus_follows_mouse: config.focus_follows_mouse,
            middle_click_action: config.middle_click_action(),
            paste_protection: config.paste_protection(),
            link_osc8: config.link_osc8,
            program_clipboard: ProgramClipboard::new(crate::clipboard::pasteboard(), config),
            clipboard_trim_trailing_spaces: config.clipboard_trim_trailing_spaces,
            selection_clear_on_typing: config.selection_clear_on_typing,
            selection_clear_on_copy: config.selection_clear_on_copy,
            paste_confirm_hook: None,
            recorded_links: None,
            quit_after_last_window_closed: config.quit_after_last_window_closed,
            initial_window_cells: config.initial_window_cells(),
            initial_window_position: config.initial_window_position(),
            first_window_placed: Cell::new(false),
            desktop_notifications: config.desktop_notifications,
            notification_throttle: RefCell::new(crate::notify::NotificationThrottle::new()),
            last_delivered_notification: RefCell::new(None),
            notify_on_command_finish: config.notify_on_command_finish(),
            notify_on_command_finish_action: config.notify_on_command_finish_action(),
            notify_on_command_finish_after: config.notify_on_command_finish_after(),
            progress_style: config.progress_style,
            confirm_close_surface: config.confirm_close_surface(),
            close_confirm_hook: None,
            window_save_state: config.window_save_state(),
            resize_overlay_mode: config.resize_overlay(),
            resize_overlay_position: config.resize_overlay_position(),
            resize_overlay_duration: config.resize_overlay_duration(),
            window_subtitle: config.window_subtitle(),
            window_new_tab_position: config.window_new_tab_position(),
            window_show_tab_bar: config.window_show_tab_bar(),
            window_step_resize: config.window_step_resize,
            macos_window_shadow: config.macos_window_shadow,
            macos_window_buttons: config.macos_window_buttons(),
            window_theme: config.window_theme(),
            session_window_theme: None,
            window_close_tab_focus: config.window_close_tab_focus(),
            system_color_scheme: qwertty_term_vt::stream::ColorScheme::Light,
            title_report: config.title_report,
            enquiry_response: config.enquiry_response_bytes().to_vec(),
            osc_color_report_format: config.osc_color_report_format(),
            image_storage_limit: config.image_storage_limit as usize,
            scrollback_limits: config.scrollback_limits(),
            vt_kam_allowed: config.vt_kam_allowed,
            scrollback_compression: config.scrollback_compression,
            vt_window_resize_allowed: config.vt_window_resize_allowed,
            tmux_tabs: HashMap::new(),
            tmux_hidden_controls: std::collections::HashSet::new(),
        })))
    }

    /// Number of live tabs (for tests / smoke assertions).
    pub fn tab_count(&self) -> usize {
        self.0.borrow().registry.len()
    }

    /// Open a brand-new window (its own tab). Returns the new tab id.
    pub fn new_window(&self) -> Option<TabId> {
        self.spawn_tab(None, None)
    }

    /// Open a new tab in `parent`'s window group, inheriting the *focused*
    /// surface's pwd.
    pub fn new_tab_in(&self, parent: TabId) -> Option<TabId> {
        // tmux-managed tab: focus is in a tmux window, so redirect Cmd-T to a
        // tmux `new-window` (Josh's iTerm2-style choice) — it appears as another
        // native tab in the same session via the `%window-add` reconcile.
        // Creating a normal native tab instead would sit outside the session and
        // leave a rogue tab (ADR 006 slice 5e). The new tab arrives async, so
        // there is no id to return synchronously.
        let focused = self.0.borrow().tabs.get(&parent).map(|t| t.tree.focused());
        if let Some(focused) = focused
            && let Some(src) = self.tmux_pane_of(parent, focused)
        {
            self.redirect_tmux_action(src, focused, TmuxNativeAction::NewWindow);
            return None;
        }
        let pwd = {
            let state = self.0.borrow();
            state
                .tabs
                .get(&parent)
                .and_then(|t| t.focused_surface())
                .and_then(|s| s.engine().pwd())
                .and_then(|p| tabs::inherit_pwd(Some(&p)))
        };
        self.spawn_tab(pwd, Some(parent))
    }

    /// Close a tab: drop its bundle, close its window, update the registry.
    ///
    /// `NSWindow::close` synchronously transfers key focus to a sibling tab,
    /// which fires `windowDidBecomeKey:` → [`Controller::set_active`] →
    /// `borrow_mut`. So the controller borrow must be released *before* the
    /// close, or that re-entrant borrow panics ("already borrowed"). We remove
    /// the tab bundle under a scoped borrow, drop it, then close the window with
    /// no borrow held, then re-borrow to update the registry.
    pub fn close_tab(&self, tab: TabId) {
        tmux_trace!("close_tab({:?})", tab.0);
        let removed = self.0.borrow_mut().tabs.remove(&tab);
        if let Some(t) = removed {
            // No controller borrow is held here: the synchronous
            // windowDidBecomeKey → set_active re-entrancy is now safe.
            self.select_tab_before_closing(&t.window);
            t.window.close();
        }
        let state = &mut *self.0.borrow_mut();
        state.program_clipboard.forget_closed_panes(&state.tabs);
        state.registry.remove(tab);
    }

    /// The active tab, if any.
    pub fn active_tab(&self) -> Option<TabId> {
        self.0.borrow().registry.active()
    }

    // -- quick terminal ---------------------------------------------------

    /// Toggle the quick-terminal dropdown: create it on first use, then animate
    /// it in (if hidden) or out (if visible). The QT is a borderless,
    /// `popUpMenu`-level window hosting one surface, positioned by
    /// `quick-terminal-position`/`-size` and slid in/out over
    /// `quick-terminal-animation-duration` (upstream `QuickTerminalController`).
    pub fn toggle_quick_terminal(&self) {
        // If the QT existed but its shell exited (its tab was closed), forget
        // the stale state so we recreate a fresh dropdown.
        {
            let mut state = self.0.borrow_mut();
            if state.quick_terminal.is_some() && !state.tabs.contains_key(&QUICK_TERMINAL_TAB) {
                state.quick_terminal = None;
            }
        }

        let exists = self.0.borrow().quick_terminal.is_some();
        if !exists {
            if !self.build_quick_terminal() {
                return;
            }
            self.animate_quick_terminal(true);
            return;
        }

        let visible = self
            .0
            .borrow()
            .quick_terminal
            .as_ref()
            .map(|q| q.visible)
            .unwrap_or(false);
        self.animate_quick_terminal(!visible);
    }

    /// Build the quick-terminal window + surface (lazy, first toggle). Returns
    /// whether it was created (false if the surface couldn't be built, e.g. no
    /// PTY). Mirrors [`Self::spawn_tab`] but with a borderless key-capable
    /// window kept out of the tab registry.
    fn build_quick_terminal(&self) -> bool {
        let mtm = self.0.borrow().mtm;
        let scale = 2.0; // provisional; corrected from the real window below.
        let tab = QUICK_TERMINAL_TAB;
        let surface_id = SurfaceId(0);

        let Some(mut surface) = self.build_surface(mtm, tab, surface_id, scale, None) else {
            return false;
        };
        let default_bg = surface.default_bg;

        let controller_ptr: *const Controller = self;
        let container = crate::splitview::SplitContainer::new(
            mtm,
            controller_ptr,
            tab,
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(INITIAL_WIDTH, INITIAL_HEIGHT),
            ),
        );
        container.addSubview(&surface.view);

        let window = make_quick_terminal_window(mtm, &container);
        set_window_background(&window, default_bg);

        let delegate = QuickTermDelegate::new(mtm, self.clone());
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let mut tree = SplitTree::leaf(surface_id);
        tree.focus(surface_id);

        let real_scale = window.backingScaleFactor();
        surface.scale = real_scale;
        if (real_scale - scale).abs() > f64::EPSILON {
            let family = self.0.borrow().font_family.clone();
            surface.rebuild_font(family.as_deref());
        }

        let mut surfaces = HashMap::new();
        surfaces.insert(surface_id, surface);

        let mut qt_tab = Tab {
            tree,
            surfaces,
            window: window.clone(),
            container: container.clone(),
            dividers: Vec::new(),
            // Reuse the normal delegate slot for a placeholder; the QT's real
            // delegate is the `QuickTermDelegate` stored in `QuickTerminal`.
            _window_delegate: WindowDelegate::new(mtm, self.clone(), tab),
            next_surface: 1,
            created: std::time::Instant::now(),
            last_title: RefCell::new(String::new()),
            last_subtitle: RefCell::new(String::new()),
            bell_ringing: Cell::new(false),
            resize_overlay: RefCell::new(None),
            resize_overlay_deadline: Cell::new(None),
        };

        // Size the window to the configured dropdown size on the target screen,
        // placed at its off-screen initial origin (alpha 0), before layout.
        if let Some((frame, _)) = self.quick_terminal_frames(mtm, &window) {
            window.setFrame_display(frame, false);
        }
        qt_tab.relayout(controller_ptr, tab, mtm);

        {
            let mut state = self.0.borrow_mut();
            state.tabs.insert(tab, qt_tab);
            state.quick_terminal = Some(QuickTerminal {
                visible: false,
                _delegate: delegate,
            });
        }
        true
    }

    /// The `(initial, final)` window frames for the quick terminal on its
    /// target screen, from the configured position + size. `None` if there's
    /// no screen. Both are full `NSRect`s (origin + the configured size).
    fn quick_terminal_frames(
        &self,
        mtm: MainThreadMarker,
        window: &NSWindow,
    ) -> Option<(NSRect, NSRect)> {
        let cfg = self.0.borrow().quick_terminal_config;
        // Prefer the window's current screen; fall back to the main screen.
        let screen = window.screen().or_else(|| NSScreen::mainScreen(mtm))?;
        let vf = screen.visibleFrame();
        let visible = crate::quickterm::Rect {
            x: vf.origin.x,
            y: vf.origin.y,
            width: vf.size.width,
            height: vf.size.height,
        };
        let (w, h) = cfg
            .size
            .calculate(cfg.position, visible.width, visible.height);
        let (ix, iy) = crate::quickterm::initial_origin(cfg.position, &visible, w, h);
        let (fx, fy) = crate::quickterm::final_origin(cfg.position, &visible, w, h);
        let size = NSSize::new(w, h);
        Some((
            NSRect::new(NSPoint::new(ix, iy), size),
            NSRect::new(NSPoint::new(fx, fy), size),
        ))
    }

    /// Animate the quick terminal in (`show = true`) or out. Idempotent: a
    /// no-op if already in the requested state. Grabs everything it needs under
    /// a scoped borrow, then runs the AppKit animation with **no controller
    /// borrow held** (the completion + key-window changes re-enter the
    /// controller — the house re-entrancy rule).
    fn animate_quick_terminal(&self, show: bool) {
        let mtm = self.0.borrow().mtm;
        let (window, duration) = {
            let state = self.0.borrow();
            let Some(qt) = state.quick_terminal.as_ref() else {
                return;
            };
            if qt.visible == show {
                return;
            }
            let Some(t) = state.tabs.get(&QUICK_TERMINAL_TAB) else {
                return;
            };
            (
                t.window.clone(),
                state.quick_terminal_config.animation_duration,
            )
        };

        let Some((initial, final_)) = self.quick_terminal_frames(mtm, &window) else {
            return;
        };

        // Record the new visibility up front (so a resign fired mid-animation
        // sees the intended state).
        if let Some(qt) = self.0.borrow_mut().quick_terminal.as_mut() {
            qt.visible = show;
        }

        // Raise above the menu bar so a top/edge dropdown can render over
        // everything (upstream uses `.popUpMenu`).
        window.setLevel(POPUP_MENU_WINDOW_LEVEL);

        if show {
            // Start off-screen + invisible, order in, then animate to the
            // in-position frame at full alpha.
            window.setFrame_display(initial, false);
            window.setAlphaValue(0.0);
            window.makeKeyAndOrderFront(None);
            // Focus the surface so typing lands in the dropdown.
            if let Some(view) = self.surface_view(QUICK_TERMINAL_TAB, SurfaceId(0)) {
                window.makeFirstResponder(Some(&view));
            }
            run_window_slide(&window, final_, 1.0, duration, None);
        } else {
            // Animate back to the off-screen frame + invisible, then order out.
            let window_out = window.clone();
            run_window_slide(
                &window,
                initial,
                0.0,
                duration,
                Some(Box::new(move || window_out.orderOut(None))),
            );
        }
    }

    /// Called from the QT window delegate's `windowDidResignKey:`. If
    /// `quick-terminal-autohide` is on and the dropdown is visible, animate it
    /// out. No controller borrow is held across the animation.
    pub fn quick_terminal_autohide_on_resign(&self) {
        let (autohide, visible) = {
            let state = self.0.borrow();
            (
                state.quick_terminal_config.autohide,
                state
                    .quick_terminal
                    .as_ref()
                    .map(|q| q.visible)
                    .unwrap_or(false),
            )
        };
        if autohide && visible {
            self.animate_quick_terminal(false);
        }
    }

    /// Whether the quick terminal is currently animated in (smoke/test).
    pub fn quick_terminal_visible(&self) -> bool {
        self.0
            .borrow()
            .quick_terminal
            .as_ref()
            .map(|q| q.visible)
            .unwrap_or(false)
    }

    /// The quick terminal's current window frame as `(x, y, w, h)`
    /// (smoke/test), or `None` if it hasn't been created.
    pub fn quick_terminal_frame(&self) -> Option<(f64, f64, f64, f64)> {
        let state = self.0.borrow();
        let t = state.tabs.get(&QUICK_TERMINAL_TAB)?;
        let f = t.window.frame();
        Some((f.origin.x, f.origin.y, f.size.width, f.size.height))
    }

    /// The quick terminal's target in-position frame `(x, y, w, h)` for the
    /// current config/screen (smoke/test): what the window frame should equal
    /// once fully animated in.
    pub fn quick_terminal_final_frame(&self) -> Option<(f64, f64, f64, f64)> {
        let mtm = self.0.borrow().mtm;
        let window = self
            .0
            .borrow()
            .tabs
            .get(&QUICK_TERMINAL_TAB)?
            .window
            .clone();
        let (_, final_) = self.quick_terminal_frames(mtm, &window)?;
        Some((
            final_.origin.x,
            final_.origin.y,
            final_.size.width,
            final_.size.height,
        ))
    }

    /// Re-resolve `tab`'s backing scale from its window and reflow it. Called on
    /// window resize and on a backing-property change (e.g. the window moved to
    /// a display with a different scale). Keeps three things in lockstep after
    /// the initial `spawn_tab`: the font grid (rebuilt if the scale changed),
    /// the engine/PTY grid (reflowed to the new view size), and the render
    /// layer's `contentsScale` (re-applied in `reflow`). Without this, resizing
    /// the window or dragging it between a Retina and non-Retina display leaves
    /// the presented surface at the wrong size/scale — the same
    /// device-pixel-vs-points mismatch that blanks the window at startup.
    pub fn resync_tab_geometry(&self, tab: TabId) {
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let family = state.font_family.clone();
        let mtm = state.mtm;
        let overlay_mode = state.resize_overlay_mode;
        let overlay_position = state.resize_overlay_position;
        let overlay_duration = state.resize_overlay_duration;
        if let Some(t) = state.tabs.get_mut(&tab) {
            let new_scale = t.window.backingScaleFactor();
            // The container is the window's content view, so AppKit has already
            // sized it; re-lay-out (per-pane frames + grids follow the new
            // bounds/scale) and rebuild the fonts per pane if the scale changed.
            let scale_changed = t
                .focused_surface()
                .map(|s| (new_scale - s.scale).abs() > f64::EPSILON)
                .unwrap_or(true);
            if scale_changed {
                let family = family.clone();
                for surface in t.surfaces.values_mut() {
                    surface.scale = new_scale;
                    surface.rebuild_font(family.as_deref());
                }
            }
            t.relayout(controller_ptr, tab, mtm);
            // Resize overlay: flash the new `cols ⨯ rows` over the pane. A 500ms
            // startup gate suppresses the window-open resize storm for the
            // default `after-first`; `always` shows immediately.
            use crate::resize_overlay::ResizeOverlayMode;
            if overlay_mode != ResizeOverlayMode::Never {
                let now = std::time::Instant::now();
                let past_startup =
                    now.duration_since(t.created) >= std::time::Duration::from_millis(500);
                if (overlay_mode == ResizeOverlayMode::Always || past_startup)
                    && let Some((cols, rows)) = t.focused_surface().map(|s| (s.cols, s.rows))
                {
                    t.show_resize_overlay(mtm, cols, rows, overlay_position, now, overlay_duration);
                }
            }
        }
        drop(state);
        // If this is a tmux-window tab, tell tmux the new window size by resizing
        // the (hidden) control surface's pty — tmux re-lays-out and emits
        // `%layout-change`, which reflows the pane terminals (bug: a window resize
        // otherwise never reaches tmux; the control surface is in a separate tab).
        self.propagate_tmux_window_resize(tab);
    }

    /// The tab's [`SplitContainer`](crate::splitview::SplitContainer) was resized
    /// by AppKit (`setFrameSize:`). This fires for window resizes *and* for
    /// content-area changes that never post `windowDidResize:` — the native tab
    /// bar appearing/disappearing. Re-lay-out the panes to the new bounds.
    ///
    /// Re-entrancy: `relayout` (under `resync_tab_geometry` or `spawn_tab`) can
    /// itself provoke AppKit into a synchronous `setFrameSize:` while the
    /// controller is already borrowed; those outer callers re-lay-out anyway, so
    /// a failed `try_borrow_mut` is safely skipped rather than panicking.
    pub fn container_resized(&self, tab: TabId) {
        let controller_ptr: *const Controller = self;
        let Ok(mut state) = self.0.try_borrow_mut() else {
            return;
        };
        let mtm = state.mtm;
        if let Some(t) = state.tabs.get_mut(&tab) {
            t.relayout(controller_ptr, tab, mtm);
        }
    }

    /// The active tab's `NSWindow` (smoke/test only): the target the synthetic
    /// key events are delivered to. `None` if there is no active tab.
    pub fn active_window(&self) -> Option<Retained<NSWindow>> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state.tabs.get(&tab).map(|t| t.window.clone())
    }

    /// Any tab window currently visible on screen. Used to rebind the render
    /// display link off a window that was ordered out (a hidden tmux control
    /// tab), so the render loop keeps ticking against a window that presents.
    fn first_visible_window(&self) -> Option<Retained<NSWindow>> {
        let state = self.0.borrow();
        state
            .tabs
            .values()
            .map(|t| t.window.clone())
            .filter(|w| w.isVisible())
            .max_by_key(|w| on_screen(w))
    }

    /// The active tab's *focused* pane view (smoke/test only): used to force it
    /// to become first responder before delivering synthetic key events.
    pub fn active_view(&self) -> Option<Retained<TerminalView>> {
        let state = self.0.borrow();
        let tab = state.registry.active()?;
        state
            .tabs
            .get(&tab)
            .and_then(|t| t.focused_surface())
            .map(|s| s.view.clone())
    }

    /// Close the focused pane of `tab`, gated by `confirm-close-surface` when a
    /// process is running. The cmd+w / `close_surface` behavior: the last pane's
    /// collapse closes the tab (today's model for single-pane tabs). Shared by
    /// the Close-Tab menu item and the `close_surface`/`close_tab` keybinds.
    fn close_focused_confirmed(&self, tab: TabId) {
        let focused = self.0.borrow().tabs.get(&tab).map(|t| t.tree.focused());
        let Some(surface) = focused else { return };
        // A tmux pane close is a *tmux* operation: `close_surface` redirects it to
        // `kill-pane` and the reconcile removes the surface (I3). Do that before
        // the confirm, matching `close_tab_confirmed`, which already redirects a
        // tmux tab close without confirming. Confirming here instead fired the
        // "Close Terminal? The terminal still has a running process" alert on
        // every Cmd-W in a tmux pane: the prompt check reads the Viewer's pane
        // terminal, whose OSC 133 state is only as good as what `%output` has
        // delivered so far, so it routinely reports "not at a prompt" for a pane
        // that plainly is.
        if self.tmux_pane_of(tab, surface).is_some() {
            self.close_surface(tab, surface);
            return;
        }
        if self.confirm_close_surface(tab, surface) {
            self.close_surface(tab, surface);
        }
    }

    /// Close a whole *tab* (the Close-Tab menu item / `close_tab` keybind), as
    /// distinct from closing one pane (`close_surface`). For a **tmux-managed
    /// tab** this is redirected to a tmux `kill-window` (ADR 006 slice 5e — gap
    /// 1): tmux owns the layout, so the native tab is removed by the resulting
    /// reconcile, never closed directly (I3). For an ordinary tab it falls back
    /// to closing the focused pane (whose last-pane collapse closes the tab —
    /// today's single-pane-tab model).
    fn close_tab_confirmed(&self, tab: TabId) {
        if let Some((ctrl_tab, ctrl_surface, window_id)) = self.tmux_window_tab(tab) {
            self.redirect_tmux_kill_window(
                DisplaySource {
                    control_tab: ctrl_tab,
                    control_surface: ctrl_surface,
                },
                window_id,
            );
            return;
        }
        if self.is_tmux_managed_tab(tab) {
            // tmux-managed but not resolvable to a window id (should not happen
            // now that registration precedes the tab going live). Do nothing
            // rather than closing it natively: tmux owns the layout (I3), and a
            // native close here desyncs or tears down the session.
            return;
        }
        self.close_focused_confirmed(tab);
    }

    /// Toggle native macOS full-screen for `tab`'s window (the `toggle_fullscreen`
    /// keybind / View menu "Enter Full Screen", NSWindow's own animation).
    fn toggle_fullscreen(&self, tab: TabId) {
        let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
        if let Some(window) = window {
            window.toggleFullScreen(None);
        }
    }

    /// Read text from the focused pane's engine via `read` (locks the engine
    /// under a shared borrow). `None` if there is no focused surface, or `read`
    /// returns `None` (e.g. an empty selection).
    fn focused_engine_text(
        &self,
        tab: TabId,
        read: impl FnOnce(&Engine) -> Option<String>,
    ) -> Option<String> {
        let state = self.0.borrow();
        let t = state.tabs.get(&tab)?;
        let s = t.surfaces.get(&t.tree.focused())?;
        read(&s.engine())
    }

    /// Write `text` to a `kind` temp file, then copy/paste/open its path per `ws`
    /// (shared by the `write_scrollback_file`/`write_screen_file`/
    /// `write_selection_file` keybind actions). Only plain text is produced
    /// today; the `vt`/`html` formats fall back to plain.
    fn write_screen_action(
        &self,
        tab: TabId,
        ws: qwertty_term_input::binding::action::WriteScreen,
        text: &str,
        kind: &str,
    ) {
        use qwertty_term_input::binding::action::WriteScreenAction;

        let Some(path) = write_temp_text_file(text, kind) else {
            return;
        };
        let path_str = path.to_string_lossy().into_owned();

        match ws.action {
            // Copy the path to the system clipboard.
            WriteScreenAction::Copy => {
                crate::clipboard::write(&path_str);
            }
            // Type the path into the focused pane (so the user can act on it).
            WriteScreenAction::Paste => {
                let mut state = self.0.borrow_mut();
                if let Some(t) = state.tabs.get_mut(&tab) {
                    let sid = t.tree.focused();
                    if let Some(s) = t.surfaces.get_mut(&sid) {
                        s.send_pty(path_str.as_bytes());
                    }
                }
            }
            // Open the file with the default OS handler.
            WriteScreenAction::Open => {
                if let Err(err) = std::process::Command::new("open").arg(&path).spawn() {
                    eprintln!("write_{kind}_file: cannot open {}: {err}", path.display());
                }
            }
        }
    }

    /// Mark `tab` active (called when its window becomes key).
    pub fn set_active(&self, tab: TabId) {
        self.0.borrow_mut().registry.activate(tab);
    }

    /// A tab's window gained/lost key status (per-pane focus reporting,
    /// app-hardening). Route the focus change to that tab's currently-focused
    /// pane ONLY — the pane the user is looking at — matching upstream
    /// `Surface.focusCallback` semantics where a window losing key sends
    /// focus-out to its focused surface and a window gaining key sends focus-in.
    /// The other panes in the tab are already unfocused and stay that way.
    ///
    /// This is the window-level half; intra-tab pane switches are handled in
    /// [`Self::focus_surface_in_tab`] / [`Self::new_split`] /
    /// [`Self::close_surface`]. Together they make mode-1004 reporting + the
    /// 200ms password poll per-SURFACE rather than the old per-TAB wiring.
    pub fn tab_window_focus(&self, tab: TabId, focused: bool) {
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        // The user is now looking at this tab: clear any bell indicator
        // (upstream clears the bell on surface focus).
        if focused {
            t.clear_bell();
        }
        let focused_id = t.tree.focused();
        if let Some(s) = t.surfaces.get_mut(&focused_id) {
            s.set_focus(focused);
        }
    }

    /// Re-read the user config from disk and re-apply the settings that are safe
    /// to change without rebuilding surfaces: the keybind `Set`, copy-on-select,
    /// the scroll multiplier, and the **theme** (palette + default fg/bg/cursor +
    /// selection colors, pushed live into every surface's engine with an
    /// immediate repaint). Bound to the `reload_config` action (default
    /// `cmd+shift+,`).
    ///
    /// Not yet re-applied here (need the font grid / window rebuild —
    /// follow-up slices, see `docs/analysis/config-core.md` §7): fonts (family/
    /// size), cursor style, and window padding. Those take effect on restart or
    /// for new surfaces until wired.
    pub fn reload_config(&self) {
        let config = crate::config::load();
        if config.is_incomplete {
            eprintln!(
                "qwertty-term: the config has errors, so clipboard settings only get stricter"
            );
        }
        self.apply_config(&config);
    }

    fn apply_config(&self, config: &crate::config::Config) {
        // Re-resolve the theme + cursor-color override (same derivation as
        // `Controller::new`).
        let (startup_colors, selection_colors) = resolve_colors(config);

        let mut state = self.0.borrow_mut();
        state.keybinds = crate::keybind::build_set(&config.keybind);
        state.copy_on_select = config.copy_on_select;
        state.option_as_alt = config.macos_option_as_alt();
        state.link_osc8 = config.link_osc8;
        state.program_clipboard.reload(config);
        state.paste_protection = config.paste_protection();
        state.scroll_multiplier = crate::scroll::ScrollMultiplier {
            precision: config.mouse_scroll_multiplier.precision,
            discrete: config.mouse_scroll_multiplier.discrete,
        }
        .clamped();

        // Apply the theme colors to the controller defaults (used by future
        // surfaces) and live to every existing surface's engine (which marks the
        // screen dirty so the palette swap repaints immediately).
        state.startup_colors = startup_colors.clone();
        state.selection_colors = selection_colors;
        // Refresh the `adjust-*` metric nudges for future surfaces; existing
        // surfaces pick up any change on their next font rebuild (a font-size
        // change), so stash them per-surface too. (A live re-metric of existing
        // panes needs the font-reload path — still a restart today.)
        let metric_modifiers = config.metric_modifiers();
        state.metric_modifiers = metric_modifiers.clone();
        // The forced-title override re-applies to every tab on the next tick.
        state.forced_title = config.forced_title().map(str::to_owned);
        // Window/tab chrome policies. `window-subtitle` re-applies on the next
        // pace-tick title sync; `window-new-tab-position` affects the next new
        // tab; `window-show-tab-bar` drives the next new window's tabbing mode
        // (existing windows keep their mode until recreated, like other
        // window-creation-time settings).
        state.window_subtitle = config.window_subtitle();
        state.window_new_tab_position = config.window_new_tab_position();
        state.window_show_tab_bar = config.window_show_tab_bar();
        state.window_step_resize = config.window_step_resize;
        state.macos_window_shadow = config.macos_window_shadow;
        state.macos_window_buttons = config.macos_window_buttons();
        state.window_theme = config.window_theme();
        state.window_close_tab_focus = config.window_close_tab_focus();
        // VT config toggles. The four live setters re-apply to every existing
        // surface's engine below; `scrollback-limit` is construction-only, so a
        // reload only affects new surfaces (upstream `Config.zig:1387`);
        // `vt-kam-allowed` is read per-keystroke, so updating the field suffices.
        state.title_report = config.title_report;
        state.enquiry_response = config.enquiry_response_bytes().to_vec();
        state.osc_color_report_format = config.osc_color_report_format();
        state.image_storage_limit = config.image_storage_limit as usize;
        state.scrollback_limits = config.scrollback_limits();
        state.vt_kam_allowed = config.vt_kam_allowed;
        state.scrollback_compression = config.scrollback_compression;
        state.vt_window_resize_allowed = config.vt_window_resize_allowed;
        let vt_toggles = VtToggles {
            title_report: state.title_report,
            enquiry_response: state.enquiry_response.clone(),
            osc_color_report_format: state.osc_color_report_format,
            color_scheme: state.color_scheme(),
            image_storage_limit: state.image_storage_limit,
            clipboard: state.program_clipboard.engine_settings(),
            scrollback_limits: state.scrollback_limits,
        };
        // `window-theme` re-applies live to every existing window (appearance is
        // freely settable at runtime).
        state.apply_window_theme_to_all();
        // `window-save-state` too, for the windows that are open and for macOS at the next quit.
        state.window_save_state = config.window_save_state();
        apply_window_save_state_default(state.window_save_state);
        let restorable = state.window_save_state != crate::config::WindowSaveState::Never;
        for (id, tab) in &state.tabs {
            if *id != QUICK_TERMINAL_TAB {
                set_window_restorable(&tab.window, restorable);
            }
        }
        for tab in state.tabs.values_mut() {
            for surface in tab.surfaces.values_mut() {
                surface.selection_colors = selection_colors;
                surface.link_osc8 = config.link_osc8;
                surface.metric_modifiers = metric_modifiers.clone();
                let scheme_report = {
                    let (mut engine, _recovered) = lock_or_recover(&surface.engine);
                    engine.set_colors(startup_colors.clone());
                    vt_toggles.apply(&mut engine);
                    engine.color_scheme_report()
                };
                // Any color may have changed, so programs hear about it even if the scheme is the
                // same (`Termio.zig:514`).
                if let Some(report) = scheme_report {
                    surface.send_pty(report);
                }
                // A control surface's tmux panes render their own Viewer-owned
                // terminals, not this engine — recolor those too, or a theme
                // reload leaves the tmux panes at their create-time colors.
                if let Some(sess) = surface.tmux.as_mut() {
                    sess.recolor_panes(&startup_colors);
                }
            }
        }

        eprintln!(
            "qwertty-term: config reloaded (keybinds, copy-on-select, scroll-multiplier, \
             theme/colors; fonts still need a restart until wired)"
        );
    }

    /// Focus `surface` within `tab` (click-to-focus / directional nav). Updates
    /// the tree's focused leaf, makes that pane's view first responder (so
    /// keystrokes/IME route there), and marks the tab active. A no-op if the
    /// surface isn't in the tab.
    pub fn focus_surface_in_tab(&self, tab: TabId, surface: SurfaceId) {
        let (view, transitioned) = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab) else {
                return;
            };
            // Per-pane focus reporting (app-hardening): remember the outgoing
            // pane so we can send it focus-OUT and the incoming pane focus-IN.
            let previous = t.tree.focused();
            if !t.tree.focus(surface) {
                return;
            }
            let transitioned = previous != surface;
            // A real transition (different pane) drives the per-surface focus
            // change: the newly-focused pane gets `focus(true)` (mode-1004 CSI I
            // + password poll on), the previous one `focus(false)` (CSI O +
            // poll off). Same-pane re-focus is a no-op for reporting.
            if transitioned {
                if let Some(prev) = t.surfaces.get_mut(&previous) {
                    prev.set_focus(false);
                }
                if let Some(next) = t.surfaces.get_mut(&surface) {
                    next.set_focus(true);
                }
            }
            (t.focused_surface().map(|s| s.view.clone()), transitioned)
        };
        // Make the newly-focused pane the first responder outside the borrow
        // (AppKit may re-enter). Its window is already key (we don't change
        // tabs here).
        if let Some(view) = view
            && let Some(window) = view.window()
        {
            window.makeFirstResponder(Some(&view));
        }
        self.0.borrow_mut().registry.activate(tab);
        // app→tmux focus sync (ADR 006 slice 5e): a real focus transition onto a
        // tmux pane makes it tmux's active pane, so bare `split-window` and the
        // active-pane indicator operate on the pane the user is actually in.
        if transitioned && let Some(src) = self.tmux_pane_of(tab, surface) {
            self.redirect_tmux_action(src, surface, TmuxNativeAction::SelectPane);
        }
    }

    /// Dispatch a resolved [`MenuAction`] against the active tab / app.
    pub fn handle_action(&self, action: MenuAction) {
        match action {
            MenuAction::NewWindow => {
                self.new_window();
            }
            MenuAction::NewTab => {
                if let Some(active) = self.active_tab() {
                    self.new_tab_in(active);
                } else {
                    self.new_window();
                }
            }
            MenuAction::CloseTab => {
                if let Some(active) = self.active_tab() {
                    self.close_tab_confirmed(active);
                }
            }
            MenuAction::Copy => self.copy_selection_from_active(),
            MenuAction::Paste => self.paste_into_active(),
            MenuAction::PasteSelection => {
                self.paste_selection_into_active();
            }
            MenuAction::FontSizeUp => self.font_size_active(FontStep::Up),
            MenuAction::FontSizeDown => self.font_size_active(FontStep::Down),
            MenuAction::FontSizeReset => self.font_size_active(FontStep::Reset),
            MenuAction::ShowNextTab => {
                self.handle_tab_action(TabAction::NextTab);
            }
            MenuAction::ShowPreviousTab => {
                self.handle_tab_action(TabAction::PreviousTab);
            }
            MenuAction::ToggleQuickTerminal => {
                self.toggle_quick_terminal();
            }
            MenuAction::Quit => {
                let mtm = self.0.borrow().mtm;
                NSApplication::sharedApplication(mtm).terminate(None);
            }
        }
    }

    // -- right-click / mouse behaviors ------------------------------------

    /// Whether the app should quit after the last window/surface closes
    /// (`quit-after-last-window-closed`).
    pub fn quit_after_last_window_closed(&self) -> bool {
        self.0.borrow().quit_after_last_window_closed
    }

    /// Deliver one desktop notification (already gated + throttled). macOS
    /// notifications proper (`UNUserNotificationCenter`) require a signed app
    /// bundle + runtime authorization, which this CLI-launched binary does not
    /// have (see ADR 0003). Until the app ships as a bundle we use the
    /// unbundled-safe fallback: bounce the Dock (informational attention) and
    /// log the title/body. The delivered `(title, body)` is recorded for the
    /// windowed smoke to observe.
    fn deliver_notification(&self, title: &str, body: &str) {
        let mtm = {
            let state = self.0.borrow();
            *state.last_delivered_notification.borrow_mut() =
                Some((title.to_owned(), body.to_owned()));
            state.mtm
        };
        if title.is_empty() {
            eprintln!("qwertty-term: notification: {body}");
        } else {
            eprintln!("qwertty-term: notification: {title} — {body}");
        }
        // Dock attention (no-op while the app is already frontmost); the real
        // OS notification lands here once bundled (ADR 0003).
        NSApplication::sharedApplication(mtm)
            .requestUserAttention(objc2_app_kit::NSRequestUserAttentionType::InformationalRequest);
    }

    /// Apply the configured initial geometry (`window-width`/`-height` cells +
    /// `window-position-x`/`-y`) to `window`, but only for the *first* window
    /// (a latch ensures later Cmd-N windows use the default size). `cell_w`/
    /// `cell_h` are the surface's device-pixel cell metrics; the content is
    /// sized to `cols × rows` cells in points (device px / scale). A no-op when
    /// no geometry is configured.
    fn apply_initial_window_geometry(&self, window: &NSWindow, cell_w: u32, cell_h: u32) {
        let (cells, position) = {
            let state = self.0.borrow();
            if state.first_window_placed.get() {
                return;
            }
            state.first_window_placed.set(true);
            (state.initial_window_cells, state.initial_window_position)
        };
        let scale = window.backingScaleFactor().max(1.0);
        if let Some((cols, rows)) = cells {
            // Cell metrics are device pixels; content-size is in points.
            let w = cols as f64 * cell_w as f64 / scale;
            let h = rows as f64 * cell_h as f64 / scale;
            window.setContentSize(NSSize::new(w, h));
        }
        if let Some((x, y)) = position {
            // `window-position-*` is pixels from the visible screen's top-left;
            // AppKit's `setFrameTopLeftPoint` is in bottom-left screen space, so
            // convert y against the screen's full height.
            let screen_h = window
                .screen()
                .map(|s| s.frame().size.height)
                .unwrap_or(0.0);
            let top_left = NSPoint::new(x as f64, screen_h - y as f64);
            window.setFrameTopLeftPoint(top_left);
        }
    }

    /// Whether closing `surface` needs a confirmation per `confirm-close-surface`
    /// and the surface's shell-integration prompt state. A dead (exited) surface
    /// never confirms; `always` confirms even at a prompt; `true` (`OnRunning`)
    /// confirms only when the cursor is not at a prompt (a command is running,
    /// or there's no shell integration to say otherwise).
    fn surface_needs_confirm_close(&self, tab: TabId, surface: SurfaceId) -> bool {
        use crate::config::ConfirmCloseSurface as C;
        let state = self.0.borrow();
        let mode = state.confirm_close_surface;
        if mode == C::Never {
            return false;
        }
        let Some(s) = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) else {
            return false;
        };
        if s.is_dead() {
            return false;
        }
        // A display pane's own engine is empty, so read the prompt state off the
        // Viewer's pane terminal (fed by `%output`) — otherwise a tmux pane sitting
        // at a shell prompt is wrongly treated as "running" and always confirms.
        let at_prompt = match s.display_source() {
            Some(src) => state
                .tabs
                .get(&src.control_tab)
                .and_then(|ct| ct.surfaces.get(&src.control_surface))
                .and_then(|cs| cs.tmux_session())
                .and_then(|sess| sess.pane_terminal(surface))
                .map(|t| t.cursor_is_at_prompt())
                .unwrap_or(false),
            None => s.engine().cursor_is_at_prompt(),
        };
        match mode {
            C::Never => false,
            C::Always => true,
            C::OnRunning => !at_prompt,
        }
    }

    /// Whether closing the whole tab/window needs confirmation — true if *any*
    /// of its panes has a running process (upstream OR-reduces the per-surface
    /// predicate for window/tab closes).
    pub fn tab_needs_confirm_close(&self, tab: TabId) -> bool {
        let surfaces: Vec<SurfaceId> = {
            let state = self.0.borrow();
            match state.tabs.get(&tab) {
                Some(t) => t.surfaces.keys().copied().collect(),
                None => return false,
            }
        };
        surfaces
            .into_iter()
            .any(|sid| self.surface_needs_confirm_close(tab, sid))
    }

    /// Run the close-confirmation modal (or the smoke hook). Returns whether the
    /// user chose to close.
    fn run_close_confirm_alert(&self, message: &str, informative: &str) -> bool {
        if let Some(answer) = self.0.borrow().close_confirm_hook {
            return answer;
        }
        let mtm = self.0.borrow().mtm;
        let alert = objc2_app_kit::NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(informative));
        alert.addButtonWithTitle(&NSString::from_str("Close"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
    }

    /// Confirm closing a single surface (split/pane), if it needs it. Returns
    /// whether to proceed with the close.
    fn confirm_close_surface(&self, tab: TabId, surface: SurfaceId) -> bool {
        if !self.surface_needs_confirm_close(tab, surface) {
            return true;
        }
        self.run_close_confirm_alert(
            "Close Terminal?",
            "The terminal still has a running process. If you close the terminal \
             the process will be killed.",
        )
    }

    /// Confirm closing a whole window (all its panes/tabs), if any pane has a
    /// running process. Returns whether to proceed. Called from
    /// `windowShouldClose:`.
    fn confirm_close_window(&self, tab: TabId) -> bool {
        if !self.tab_needs_confirm_close(tab) {
            return true;
        }
        self.run_close_confirm_alert(
            "Close Window?",
            "This window still has running processes. Closing it will terminate them.",
        )
    }

    /// Apply a font-size step to *every* pane in the active tab and rebuild
    /// their grids. Font size is a tab-wide setting (all panes share the
    /// configured size), so a step applies to all of them, then re-lay-out so
    /// the changed cell metrics re-fit each pane's grid.
    fn font_size_active(&self, step: FontStep) {
        let Some(tab) = self.active_tab() else { return };
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let family = state.font_family.clone();
        let mtm = state.mtm;
        let mut any_changed = false;
        if let Some(t) = state.tabs.get_mut(&tab) {
            for s in t.surfaces.values_mut() {
                let changed = match step {
                    FontStep::Up => s.font_size.increase(),
                    FontStep::Down => s.font_size.decrease(),
                    FontStep::Reset => s.font_size.reset(),
                };
                if changed {
                    s.rebuild_font(family.as_deref());
                    any_changed = true;
                }
            }
            if any_changed {
                t.relayout(controller_ptr, tab, mtm);
            }
        }
        drop(state);
        // A font-size change resizes the grid (bigger/smaller cells → fewer/more
        // cols/rows fit the window). For a tmux-window tab, propagate the new
        // grid to tmux so it re-lays-out and the pane terminals reflow — same
        // omission (and fix) as a window resize.
        if any_changed {
            self.propagate_tmux_window_resize(tab);
        }
    }

    /// Create a tab: a window whose content view is a [`SplitContainer`] hosting
    /// a single initial [`Surface`]. `cwd` is the new shell's directory;
    /// `tab_group_parent`, if set, adds the new window as a native tab of the
    /// parent's window.
    fn spawn_tab(&self, cwd: Option<PathBuf>, tab_group_parent: Option<TabId>) -> Option<TabId> {
        let mtm = self.0.borrow().mtm;
        let scale = 2.0; // provisional; corrected below from the real window.

        // The window the user is on, which a new window is placed next to.
        let previous_window = self.active_window();

        // Register the tab, mint the first surface id.
        let id = self.0.borrow_mut().registry.add();
        let surface_id = SurfaceId(0);

        let mut surface = self.build_surface(mtm, id, surface_id, scale, cwd.as_deref())?;
        let default_bg = surface.default_bg;

        // The container hosts the pane view(s); it is the window's content view,
        // so AppKit keeps it sized to the content area (its `setFrameSize:`
        // override triggers `container_resized` → relayout — the path that also
        // covers the tab bar appearing/disappearing).
        let controller_ptr: *const Controller = self;
        let container = crate::splitview::SplitContainer::new(
            mtm,
            controller_ptr,
            id,
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(INITIAL_WIDTH, INITIAL_HEIGHT),
            ),
        );
        container.addSubview(&surface.view);

        // `window-show-tab-bar` → the new window's tabbing mode.
        let tabbing_mode = match self.0.borrow().window_show_tab_bar {
            crate::config::WindowShowTabBar::Auto => NSWindowTabbingMode::Automatic,
            crate::config::WindowShowTabBar::Always => NSWindowTabbingMode::Preferred,
            crate::config::WindowShowTabBar::Never => NSWindowTabbingMode::Disallowed,
        };
        let window = make_window(mtm, &container, tabbing_mode);
        // Paint the window background the terminal colour so any sub-cell
        // remainder strip is seamless (see the R5 dark-band fix).
        set_window_background(&window, default_bg);
        // Window chrome config (`macos-window-shadow`, `macos-window-buttons`,
        // `window-step-resize`) — applied once at creation from the surface's
        // cell metrics. Step-resize increments are in points (device px / scale).
        {
            let (shadow, buttons, step_resize, theme) = {
                let state = self.0.borrow();
                (
                    state.macos_window_shadow,
                    state.macos_window_buttons,
                    state.window_step_resize,
                    state.window_theme(),
                )
            };
            // `window-theme`: light/dark/auto(-by-luminosity) NSAppearance, or
            // follow the system.
            apply_window_theme(&window, theme, default_bg);
            // `macos-window-shadow`: default true; only `false` changes anything
            // (upstream `TerminalWindow.swift:476`).
            window.setHasShadow(shadow);
            // `macos-window-buttons = hidden`: hide close/miniaturize/zoom
            // (upstream `TerminalWindow.swift:570`).
            if buttons == crate::config::MacWindowButtons::Hidden {
                hide_window_buttons(&window);
            }
            // `window-step-resize`: resize in whole-cell increments (upstream
            // `BaseTerminalController.swift:884`). Skip zero cell sizes (Stage
            // Manager can momentarily report a zero-size window).
            if step_resize {
                let scale = window.backingScaleFactor().max(1.0);
                let inc_w = surface.font.cell_width as f64 / scale;
                let inc_h = surface.font.cell_height as f64 / scale;
                if inc_w > 0.0 && inc_h > 0.0 {
                    window.setContentResizeIncrements(NSSize::new(inc_w, inc_h));
                }
            }
        }
        // `window-save-state`: mark the window (non-)restorable so macOS's native
        // window restoration honors the config. `never` opts every window out.
        let restorable = self.0.borrow().window_save_state != crate::config::WindowSaveState::Never;
        set_window_restorable(&window, restorable);

        let window_delegate = WindowDelegate::new(mtm, self.clone(), id);
        window.setDelegate(Some(ProtocolObject::from_ref(&*window_delegate)));

        let mut tree = SplitTree::leaf(surface_id);
        tree.focus(surface_id);

        // Correct the scale from the real window before first layout.
        let real_scale = window.backingScaleFactor();
        surface.scale = real_scale;
        if (real_scale - scale).abs() > f64::EPSILON {
            let family = self.0.borrow().font_family.clone();
            surface.rebuild_font(family.as_deref());
        }

        // A new tab takes the place of its group.
        if tab_group_parent.is_none() || tabbing_mode == NSWindowTabbingMode::Disallowed {
            place_window(&window, previous_window.as_deref());
        }

        // Apply configured initial geometry to the very first window only
        // (later Cmd-N windows keep the default size). Cell metrics are the
        // surface's device-pixel font cell; the helper converts to points.
        self.apply_initial_window_geometry(
            &window,
            surface.font.cell_width,
            surface.font.cell_height,
        );

        let view = surface.view.clone();
        let mut surfaces = HashMap::new();
        surfaces.insert(surface_id, surface);

        let mut tab = Tab {
            tree,
            surfaces,
            window: window.clone(),
            container: container.clone(),
            dividers: Vec::new(),
            _window_delegate: window_delegate,
            next_surface: 1,
            created: std::time::Instant::now(),
            last_title: RefCell::new(String::new()),
            last_subtitle: RefCell::new(String::new()),
            bell_ringing: Cell::new(false),
            resize_overlay: RefCell::new(None),
            resize_overlay_deadline: Cell::new(None),
        };
        // Lay out the single pane to the container's (AppKit-sized) bounds.
        tab.relayout(controller_ptr, id, mtm);

        self.0.borrow_mut().tabs.insert(id, tab);

        // Native tabbing: add to the parent's window group if requested. A
        // `.disallowed` window (`window-show-tab-bar = never`) never joins a
        // group — it stays a standalone window (upstream
        // `TerminalController.swift:453` gates on `tabbingMode != .disallowed`).
        if let Some(parent) = tab_group_parent
            && tabbing_mode != NSWindowTabbingMode::Disallowed
        {
            let (parent_window, position) = {
                let state = self.0.borrow();
                (
                    state.tabs.get(&parent).map(|t| t.window.clone()),
                    state.window_new_tab_position,
                )
            };
            if let Some(pw) = parent_window {
                // `window-new-tab-position`: `End` groups against the *last*
                // window in the parent's tab group so the new tab lands after
                // every existing tab; `Current` groups against the parent so it
                // lands right after the active tab (upstream
                // `TerminalController.swift:456`). If the parent has no group
                // yet, both fall back to the parent window itself.
                let anchor = match position {
                    crate::config::WindowNewTabPosition::End => pw
                        .tabGroup()
                        .and_then(|g| g.windows().iter().last())
                        .unwrap_or_else(|| pw.clone()),
                    crate::config::WindowNewTabPosition::Current => pw.clone(),
                };
                add_tab(&anchor, &window);
            }
        }

        show_window(&window);
        window.makeFirstResponder(Some(&view));
        Some(id)
    }

    // -- splits -----------------------------------------------------------

    /// Dispatch a resolved [`SplitAction`] against `tab`. Split chords come in
    /// through the view's `performKeyEquivalent:` (see [`crate::splitkeys`]).
    pub fn handle_split_action(&self, tab: TabId, action: SplitAction) {
        match action {
            SplitAction::NewSplit(dir) => self.new_split(tab, dir),
            SplitAction::GotoSplit(dir) => self.goto_split(tab, dir),
            SplitAction::GotoAdjacent(seq) => self.goto_adjacent(tab, seq),
            SplitAction::ToggleZoom => self.toggle_split_zoom(tab),
            SplitAction::ResizeSplit(dir) => self.resize_split(tab, dir),
            SplitAction::EqualizeSplits => self.equalize_splits(tab),
        }
    }

    /// Split the focused pane of `tab` in `direction`, spawning a new surface
    /// (its own shell, inheriting the focused pane's pwd) at a 50/50 ratio, then
    /// re-lay-out. The new pane becomes focused (first responder).
    pub fn new_split(&self, tab: TabId, direction: Direction) {
        let (anchor, cwd) = {
            let state = self.0.borrow();
            let Some(t) = state.tabs.get(&tab) else {
                return;
            };
            let anchor = t.tree.focused();
            let cwd = t
                .focused_surface()
                .and_then(|s| s.engine().pwd())
                .and_then(|p| tabs::inherit_pwd(Some(&p)));
            (anchor, cwd)
        };
        // tmux-managed tab: the Viewer owns this tab's layout. Redirect the
        // split to a tmux `split-window` (the resulting `%layout-change`
        // reconcile creates+renders the new pane) instead of spawning a rogue
        // native pty pane that would fight the reconcile (ADR 006 slice 5e).
        if let Some(src) = self.tmux_pane_of(tab, anchor) {
            self.redirect_tmux_action(
                src,
                anchor,
                TmuxNativeAction::Split {
                    horizontal: direction.axis() == crate::splits::Axis::Horizontal,
                    before: direction.new_is_first(),
                },
            );
            return;
        }
        self.spawn_split(tab, anchor, direction, cwd);
    }

    /// Split `anchor`'s pane of `tab` in `direction`, spawning a new surface
    /// whose shell starts in `cwd`, at a 50/50 ratio; re-lay-out and focus the
    /// new pane. Returns the new surface id, or `None` if the tab/anchor is gone
    /// or the surface fails to build. This is the shared core of interactive
    /// [`new_split`](Self::new_split) and session restore
    /// ([`rebuild_session_tree`](Self::rebuild_session_tree)).
    fn spawn_split(
        &self,
        tab: TabId,
        anchor: SurfaceId,
        direction: Direction,
        cwd: Option<PathBuf>,
    ) -> Option<SurfaceId> {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;

        // Focus the anchor (so `split` targets its leaf) + mint a fresh id.
        let (surface_id, scale) = {
            let mut state = self.0.borrow_mut();
            let t = state.tabs.get_mut(&tab)?;
            if !t.tree.focus(anchor) {
                return None;
            }
            let scale = t.window.backingScaleFactor();
            (t.mint_surface_id(), scale)
        };

        // Build the new surface outside the borrow (spawning a shell is heavy).
        let surface = self.build_surface(mtm, tab, surface_id, scale, cwd.as_deref())?;
        let view = surface.view.clone();

        // Insert into the tree + container + surface map, then re-lay-out.
        {
            let mut state = self.0.borrow_mut();
            let t = state.tabs.get_mut(&tab)?;
            // The pane that was focused before this split loses focus to the new
            // pane (per-pane focus reporting): send it focus-OUT.
            let previous = t.tree.focused();
            t.container.addSubview(&surface.view);
            t.surfaces.insert(surface_id, surface);
            t.tree.split(surface_id, direction);
            t.relayout(controller_ptr, tab, mtm);
            // `split` focuses the new pane. Route focus-out to the old pane and
            // focus-in to the new one (mode-1004 + password poll, per surface).
            if previous != surface_id
                && let Some(prev) = t.surfaces.get_mut(&previous)
            {
                prev.set_focus(false);
            }
            if let Some(next) = t.surfaces.get_mut(&surface_id) {
                next.set_focus(true);
            }
        }

        // Focus the new pane (first responder) outside the borrow.
        if let Some(window) = view.window() {
            window.makeFirstResponder(Some(&view));
        }
        Some(surface_id)
    }

    /// Capture `tab`'s restorable session: its split tree with each pane's
    /// working directory (OSC 7). Serializable via [`crate::session`] for
    /// `window-save-state`. Returns `None` if the tab is gone.
    pub fn capture_window_session(&self, tab: TabId) -> Option<crate::session::WindowSession> {
        let state = self.0.borrow();
        let t = state.tabs.get(&tab)?;
        Some(crate::session::WindowSession::new(node_to_session(
            t.tree.root(),
            t,
        )))
    }

    /// Restore a captured [`WindowSession`](crate::session::WindowSession) into a
    /// new tab: spawn the tab in the tree's leftmost cwd, rebuild the full split
    /// structure (one shell per leaf, in its saved cwd), and re-apply each
    /// split's ratio. Returns the new tab id, or `None` if the tab can't spawn.
    ///
    /// The OS side — handing this session to macOS's `NSWindowRestoration`
    /// `NSCoder` so a genuine quit+relaunch replays it — is the remaining
    /// slice-2b wiring; this method is what that (and the in-app path) drives.
    pub fn restore_window_session(&self, session: &crate::session::WindowSession) -> Option<TabId> {
        let cwd = leftmost_cwd(&session.tree).and_then(|c| tabs::inherit_pwd(Some(&c)));
        let tab = self.spawn_tab(cwd, None)?;
        // The tab's single leaf is the tree's leftmost leaf; grow the rest.
        let anchor = {
            let state = self.0.borrow();
            state.tabs.get(&tab)?.tree.focused()
        };
        self.rebuild_session_tree(tab, &session.tree, anchor);
        self.apply_session_ratios(tab, &session.tree, &mut Vec::new());
        Some(tab)
    }

    /// Recursively grow `tab`'s split tree to match `node`. `anchor` is the
    /// surface already occupying `node`'s whole slot (its leftmost leaf, spawned
    /// by the parent). For a split, `anchor` stays in the first slot and a new
    /// surface (its own shell in the second subtree's leftmost cwd) fills the
    /// second, then both subtrees recurse. Splits at 0.5; ratios are applied
    /// afterward by [`apply_session_ratios`](Self::apply_session_ratios).
    fn rebuild_session_tree(
        &self,
        tab: TabId,
        node: &crate::session::SessionNode,
        anchor: SurfaceId,
    ) {
        use crate::session::{SessionAxis, SessionNode};
        let SessionNode::Split {
            axis,
            first,
            second,
            ..
        } = node
        else {
            return; // Leaf: `anchor` already represents it.
        };
        // The direction that keeps `anchor` in the first slot and puts the new
        // surface second — matching how capture reads first/second.
        let direction = match axis {
            SessionAxis::Horizontal => Direction::Right,
            SessionAxis::Vertical => Direction::Down,
        };
        let cwd = leftmost_cwd(second).and_then(|c| tabs::inherit_pwd(Some(&c)));
        let Some(new) = self.spawn_split(tab, anchor, direction, cwd) else {
            return; // Surface failed to build; leave the partial tree as-is.
        };
        self.rebuild_session_tree(tab, first, anchor);
        self.rebuild_session_tree(tab, second, new);
    }

    /// Walk the rebuilt tree in lockstep with `node`, setting each split's ratio.
    /// The live tree's first/second orientation matches the session's (see
    /// [`rebuild_session_tree`](Self::rebuild_session_tree)), so the `false=first
    /// / true=second` `path` addresses the same split in both.
    fn apply_session_ratios(
        &self,
        tab: TabId,
        node: &crate::session::SessionNode,
        path: &mut Vec<bool>,
    ) {
        use crate::session::SessionNode;
        let SessionNode::Split {
            ratio,
            first,
            second,
            ..
        } = node
        else {
            return;
        };
        {
            let mut state = self.0.borrow_mut();
            if let Some(t) = state.tabs.get_mut(&tab) {
                t.tree.set_ratio(path, *ratio);
            }
        }
        path.push(false);
        self.apply_session_ratios(tab, first, path);
        path.pop();
        path.push(true);
        self.apply_session_ratios(tab, second, path);
        path.pop();
    }

    /// Encode `tab`'s restorable [`WindowSession`](crate::session::WindowSession)
    /// into `coder` (the window-restoration `NSCoder` macOS hands us from
    /// `window:willEncodeRestorableState:`) as a JSON `NSString` under
    /// [`SESSION_CODER_KEY`]. No-op if the tab is gone. The counterpart is
    /// [`decode_session_from`](Self::decode_session_from); the pair is exercised
    /// end-to-end (through a real `NSKeyedArchiver`) by the session smoke.
    pub fn encode_session_into(&self, coder: &objc2_foundation::NSCoder, tab: TabId) {
        let Some(session) = self.capture_window_session(tab) else {
            return;
        };
        let json = NSString::from_str(&session.to_json());
        let key = NSString::from_str(SESSION_CODER_KEY);
        // SAFETY: `json` is an `NSString` (secure-codable); the coder retains a
        // copy under `key`. Nothing here outlives the call.
        unsafe { coder.encodeObject_forKey(Some(&json), &key) };
    }

    /// Decode a [`WindowSession`](crate::session::WindowSession) previously
    /// archived by [`encode_session_into`](Self::encode_session_into) from
    /// `coder`, or `None` if the key is absent or the payload doesn't parse.
    /// Secure decode restricted to `NSString`, so a hostile archive can't
    /// instantiate an unexpected class.
    pub fn decode_session_from(
        coder: &objc2_foundation::NSCoder,
    ) -> Option<crate::session::WindowSession> {
        let key = NSString::from_str(SESSION_CODER_KEY);
        // SAFETY: we constrain the decoded class to `NSString` and only read it.
        let obj = unsafe {
            coder.decodeObjectOfClass_forKey(<NSString as objc2::ClassType>::class(), &key)
        }?;
        let s = obj.downcast::<NSString>().ok()?;
        crate::session::WindowSession::from_json(&s.to_string())
    }

    /// Rebuild `session`'s split content into `tab`'s existing (single-pane)
    /// tree: grow the current pane into the full tree and apply each ratio. Used
    /// by the window-restoration `didDecodeRestorableState` path — the OS has
    /// already recreated (or, for us, is reusing) the window, and we refill its
    /// content. The tab's current pane becomes the tree's leftmost leaf.
    pub fn restore_content_into_tab(&self, tab: TabId, session: &crate::session::WindowSession) {
        let anchor = {
            let state = self.0.borrow();
            match state.tabs.get(&tab) {
                Some(t) => t.tree.focused(),
                None => return,
            }
        };
        self.rebuild_session_tree(tab, &session.tree, anchor);
        self.apply_session_ratios(tab, &session.tree, &mut Vec::new());
    }

    /// The active tab and its window — the window macOS restoration reuses for a
    /// restored session (handing back the launch window instead of creating a
    /// duplicate). `None` if there is no active tab.
    pub fn active_window_and_tab(&self) -> Option<(Retained<NSWindow>, TabId)> {
        let tab = self.active_tab()?;
        let state = self.0.borrow();
        Some((state.tabs.get(&tab)?.window.clone(), tab))
    }

    /// The active window's restoration `identifier` (the observable proof that
    /// the restorable-window wiring set it), or `None` if unset (smoke/test).
    pub fn active_window_identifier(&self) -> Option<String> {
        let tab = self.active_tab()?;
        let state = self.0.borrow();
        let id = state.tabs.get(&tab)?.window.identifier()?;
        Some(id.to_string())
    }

    /// Move focus to the spatially-adjacent pane of `tab` in `direction`, if one
    /// exists. No-op otherwise (mirrors upstream's performable check).
    pub fn goto_split(&self, tab: TabId, direction: Direction) {
        // Directional navigation unzooms (upstream `ghosttyDidFocusSplit` with
        // `split-preserve-zoom` off, its default — we don't expose that config).
        // Unzoom first so the spatial neighbour is computed against the real
        // split layout (a zoomed layout has only one pane → no neighbours).
        let (target, was_zoomed) = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab) else {
                return;
            };
            let was_zoomed = t.tree.is_zoomed();
            if was_zoomed {
                t.tree.unzoom();
            }
            let bounds = t.container.bounds();
            let scale = t.window.backingScaleFactor();
            let container_px = crate::splits::Rect::new(
                0.0,
                0.0,
                bounds.size.width * scale,
                bounds.size.height * scale,
            );
            let divider_px = (DIVIDER_THICKNESS_PT * scale).round();
            let layout = t.tree.layout(container_px, divider_px);
            (t.tree.neighbor(direction, &layout), was_zoomed)
        };
        // If we unzoomed, re-lay-out to reveal the restored split (upstream
        // unzooms on directional nav regardless of whether a neighbour exists).
        if was_zoomed {
            let mtm = self.0.borrow().mtm;
            let controller_ptr: *const Controller = self;
            let mut state = self.0.borrow_mut();
            if let Some(t) = state.tabs.get_mut(&tab) {
                t.relayout(controller_ptr, tab, mtm);
            }
        }
        if let Some(target) = target {
            self.focus_surface_in_tab(tab, target);
        }
    }

    /// Move focus to the previous / next pane of `tab` in flatten order (wraps).
    pub fn goto_adjacent(&self, tab: TabId, seq: Sequential) {
        // Like directional nav, prev/next unzooms (upstream default).
        let (target, was_zoomed) = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab) else {
                return;
            };
            let was_zoomed = t.tree.is_zoomed();
            if was_zoomed {
                t.tree.unzoom();
            }
            (t.tree.adjacent(seq), was_zoomed)
        };
        if was_zoomed {
            let mtm = self.0.borrow().mtm;
            let controller_ptr: *const Controller = self;
            let mut state = self.0.borrow_mut();
            if let Some(t) = state.tabs.get_mut(&tab) {
                t.relayout(controller_ptr, tab, mtm);
            }
        }
        if let Some(target) = target {
            self.focus_surface_in_tab(tab, target);
        }
    }

    /// Toggle zoom on `tab`'s focused pane (upstream `toggle_split_zoom`): the
    /// focused pane fills the whole content area (all others hidden), or, if it
    /// was already zoomed, restores the split layout. A single-pane tab can't
    /// zoom (no-op). Re-lays-out so the zoomed pane reflows to the full container
    /// and the hidden panes are removed from view; focus stays on the same pane.
    pub fn toggle_split_zoom(&self, tab: TabId) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        t.tree.toggle_zoom();
        t.relayout(controller_ptr, tab, mtm);
    }

    /// Resize `tab`'s focused split in `direction` by the fixed step (upstream
    /// `resize_split`, 10pt): move the nearest ancestor split of the matching
    /// axis, then re-lay-out both adjacent panes (engine + PTY resize). Resets
    /// zoom. No-op if there's no matching-axis split to resize.
    pub fn resize_split(&self, tab: TabId, direction: Direction) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        // tmux owns the layout (I3): mutating the native tree on a tmux tab would
        // desync and snap back. The divider *drag* routes to `resize-pane`;
        // keyboard split-resize is a no-op here until it's wired to a relative
        // `resize-pane -L/-R/-U/-D` (follow-up).
        if t.surfaces.values().any(|s| s.display_source().is_some()) {
            return;
        }
        let scale = t.window.backingScaleFactor();
        let bounds = t.container.bounds();
        let container_px = crate::splits::Rect::new(
            0.0,
            0.0,
            bounds.size.width * scale,
            bounds.size.height * scale,
        );
        let divider_px = (DIVIDER_THICKNESS_PT * scale).round();
        // The step is in points; scale to device pixels to match the tree's
        // pixel-space geometry (same convention as `drag_divider`).
        let step_px = crate::splitkeys::RESIZE_STEP_PT * scale;
        t.tree
            .resize_dir(direction, step_px, container_px, divider_px);
        t.relayout(controller_ptr, tab, mtm);
    }

    /// Equalize `tab`'s splits (upstream `equalize_splits`): every split's ratio
    /// becomes its children's leaf-count weight, then re-lay-out. Preserves zoom.
    pub fn equalize_splits(&self, tab: TabId) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
        };
        // I3: tmux owns a tmux tab's layout; equalizing the native tree would
        // desync. No-op here (a tmux `select-layout even-*` wiring is a follow-up).
        if t.surfaces.values().any(|s| s.display_source().is_some()) {
            return;
        }
        t.tree.equalize();
        t.relayout(controller_ptr, tab, mtm);
    }

    /// Close a surface (pane) within `tab`: collapse its parent split so the
    /// sibling absorbs the space, drop the pane's view + IO, re-lay-out, and move
    /// focus to the sibling. If it was the tab's last pane, close the whole tab
    /// (today's behaviour). Called on `cmd+w` (focused pane) and on a pane's
    /// shell exit.
    pub fn close_surface(&self, tab: TabId, surface: SurfaceId) {
        // tmux-managed tab: redirect the pane close to a tmux `kill-pane`. tmux's
        // `%layout-change` (or `%window-close` for the last pane) reconcile then
        // removes the native surface/tab — closing it natively here would fight
        // that reconcile (ADR 006 slice 5e).
        if let Some(src) = self.tmux_pane_of(tab, surface) {
            self.redirect_tmux_action(src, surface, TmuxNativeAction::KillPane);
            return;
        }

        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;

        // Mutate the tree + surface map under a scoped borrow; capture whether
        // the tab should close and the new focus target.
        enum Outcome {
            CloseTab,
            Refocus(Option<Retained<TerminalView>>),
        }
        let outcome = {
            let mut state = self.0.borrow_mut();
            let Some(t) = state.tabs.get_mut(&tab) else {
                return;
            };
            // Per-pane focus reporting: note who was focused before the close so
            // we only send focus-IN to the sibling if focus actually MOVED to it
            // (closing an unfocused, e.g. crashed/exited, pane leaves focus put).
            let previous_focus = t.tree.focused();
            match t.tree.close(surface) {
                None => Outcome::CloseTab,
                Some(new_focus) => {
                    // Remove the pane bundle (drops its view + joins io threads).
                    // The closed pane's io is torn down, so no focus-out for it.
                    if let Some(dead) = t.surfaces.remove(&surface) {
                        dead.view.removeFromSuperview();
                    } else {
                        return; // already gone
                    }
                    t.relayout(controller_ptr, tab, mtm);
                    // If focus moved to the sibling (the closed pane was the
                    // focused one), send that sibling focus-IN (mode-1004 + poll).
                    if previous_focus == surface
                        && new_focus != surface
                        && let Some(next) = t.surfaces.get_mut(&new_focus)
                    {
                        next.set_focus(true);
                    }
                    let view = t.surfaces.get(&new_focus).map(|s| s.view.clone());
                    Outcome::Refocus(view)
                }
            }
        };

        {
            let state = &mut *self.0.borrow_mut();
            state.program_clipboard.forget_closed_panes(&state.tabs);
        }
        match outcome {
            Outcome::CloseTab => self.close_tab(tab),
            Outcome::Refocus(view) => {
                if let Some(view) = view
                    && let Some(window) = view.window()
                {
                    window.makeFirstResponder(Some(&view));
                }
            }
        }
    }

    /// A divider drag: `coord` is the pointer's position along the split's axis
    /// in *container point space*. Convert it to a ratio against the split's own
    /// rect (from [`SplitTree::split_rect`]), set it, and re-lay-out both
    /// adjacent panes (each pane's engine + PTY resizes to its new rect).
    pub fn drag_divider(&self, tab: TabId, path: &[bool], coord: f64) {
        let mtm = self.0.borrow().mtm;
        let controller_ptr: *const Controller = self;
        let mut state = self.0.borrow_mut();
        let Some(t) = state.tabs.get_mut(&tab) else {
            return;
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
        let Some((split_rect, axis)) = t.tree.split_rect(path, container_px, divider_px) else {
            return;
        };
        // Convert the pointer position into a ratio within the split's own rect.
        // `coord` is in points; scale to pixels to match `split_rect`.
        let coord_px = coord * scale;
        let (origin, span) = match axis {
            crate::splits::Axis::Horizontal => (split_rect.x, (split_rect.w - divider_px).max(1.0)),
            crate::splits::Axis::Vertical => (split_rect.y, (split_rect.h - divider_px).max(1.0)),
        };
        let ratio = crate::splits::clamp_ratio((coord_px - origin) / span);

        // On a tmux-window tab, tmux owns the layout (I3): translate the drag
        // into a `resize-pane` and let the `%layout-change` reconcile move the
        // native divider — do NOT mutate the tree directly (it would desync and
        // snap back, and the pane terminals wouldn't reflow). `None` = ordinary
        // tab; do the native ratio drag.
        let tmux_resize = if let Some(src) = t.surfaces.values().find_map(|s| s.display_source()) {
            let first_extent = ratio * span;
            let (cw, ch) = t
                .surfaces
                .values()
                .next()
                .map(|s| {
                    (
                        s.font.cell_width.max(1) as f64,
                        s.font.cell_height.max(1) as f64,
                    )
                })
                .unwrap_or((1.0, 1.0));
            // Probe the centre of the first (before-side) child to pick a pane in
            // that row/column; tmux resizes its shared border. Target the child's
            // new cell extent along the split axis.
            let (probe_x, probe_y, width, height) = match axis {
                crate::splits::Axis::Horizontal => (
                    origin + first_extent * 0.5,
                    split_rect.y + split_rect.h * 0.5,
                    Some((first_extent / cw).max(1.0) as usize),
                    None,
                ),
                crate::splits::Axis::Vertical => (
                    split_rect.x + split_rect.w * 0.5,
                    origin + first_extent * 0.5,
                    None,
                    Some((first_extent / ch).max(1.0) as usize),
                ),
            };
            let layout = t.tree.layout(container_px, divider_px);
            t.tree
                .hit_test(probe_x, probe_y, &layout)
                .map(|pane_surface| (src, pane_surface, width, height))
        } else {
            t.tree.set_ratio(path, ratio);
            t.relayout(controller_ptr, tab, mtm);
            None
        };
        drop(state);
        if let Some((src, pane_surface, width, height)) = tmux_resize {
            self.redirect_tmux_resize_pane(src, pane_surface, width, height);
        }
    }
}

/// Which way a font-size step goes.
enum FontStep {
    Up,
    Down,
    Reset,
}

/// Map a live split-tree node to its serializable session form, resolving each
/// leaf's working directory from its surface's engine (OSC 7).
/// The `NSCoder` key our window-session JSON is archived under in the macOS
/// window-restoration state. A namespaced constant so a future key can't
/// silently collide with AppKit's own restorable-state keys.
const SESSION_CODER_KEY: &str = "term.qwertty.windowSession";

/// The restoration `identifier` set on every restorable window, matched by the
/// app delegate's `restoreWindowWithIdentifier:` on relaunch.
const WINDOW_RESTORATION_IDENTIFIER: &str = "term.qwertty.mainWindow";

fn node_to_session(node: &crate::splits::Node, t: &Tab) -> crate::session::SessionNode {
    use crate::session::{SessionAxis, SessionNode};
    use crate::splits::{Axis, Node};
    match node {
        Node::Leaf(sid) => SessionNode::Leaf {
            cwd: t.surfaces.get(sid).and_then(|s| s.engine().pwd()),
        },
        Node::Split(split) => SessionNode::Split {
            axis: match split.axis {
                Axis::Horizontal => SessionAxis::Horizontal,
                Axis::Vertical => SessionAxis::Vertical,
            },
            ratio: split.ratio,
            first: Box::new(node_to_session(&split.first, t)),
            second: Box::new(node_to_session(&split.second, t)),
        },
    }
}

/// The working directory of a session tree's leftmost leaf — the cwd a
/// single-pane restore spawns the shell in.
fn leftmost_cwd(node: &crate::session::SessionNode) -> Option<String> {
    use crate::session::SessionNode;
    match node {
        SessionNode::Leaf { cwd } => cwd.clone(),
        SessionNode::Split { first, .. } => leftmost_cwd(first),
    }
}

// ---------------------------------------------------------------------------
// AppDelegate + menu target
// ---------------------------------------------------------------------------

/// Ivars for the app delegate: the controller and a smoke auto-exit deadline.
pub struct DelegateIvars {
    controller: Controller,
    /// Auto-exit after this many milliseconds (smoke mode), 0 = never.
    smoke_ms: u64,
    /// Synthetic-input smoke: text to type into the active tab after launch,
    /// then assert echoes/output before exiting. Empty = disabled. See
    /// [`AppDelegate::run_type_smoke`].
    smoke_type: RefCell<String>,
    /// Tab-strip geometry smoke (`QWERTTY_TERM_SMOKE_GEOMETRY`): dump + assert the
    /// window geometry across the 1-tab → 2-tab → 1-tab transition, then exit.
    /// See [`AppDelegate::run_geometry_smoke`].
    smoke_geometry: bool,
    /// Tab-navigation keybind smoke (`QWERTTY_TERM_SMOKE_TABKEYS`): open 3 tabs,
    /// drive the built-in tab chords, and assert the active-tab index after each
    /// (plus the pty-encoding regression: tab chords send nothing, plain Tab /
    /// Shift+Tab still encode). See [`AppDelegate::run_tabkeys_smoke`].
    smoke_tabkeys: bool,
    /// Splits smoke (`QWERTTY_TERM_SMOKE_SPLITS`): split right then down (3 panes),
    /// assert 3 live shells with isolated input, directional focus walk, divider
    /// resize, and close-collapse. See [`AppDelegate::run_splits_smoke`].
    smoke_splits: bool,
    /// Splits smoke phase state carried from phase 1 to phase 2: the tab under
    /// test and each pane's `(SurfaceId, unique marker)`.
    splits_state: RefCell<Option<SplitsSmokeState>>,
    /// Keybind smoke (`QWERTTY_TERM_SMOKE_KEYBIND`): drive the seeded shift+enter
    /// `text:` binding + a plain enter through the real key path and assert the
    /// pty round-trip. See [`AppDelegate::run_keybind_smoke`].
    smoke_keybind: bool,
    /// Focus-reporting smoke (`QWERTTY_TERM_SMOKE_FOCUS`): two `cat -v` panes with
    /// mode 1004 on; focus-switch and assert focus-in/out bytes reach the right
    /// ptys. See [`AppDelegate::run_focus_smoke`].
    smoke_focus: bool,
    /// Focus smoke phase state: the tab + the two panes' `(SurfaceId)` ids.
    focus_state: RefCell<Option<(TabId, SurfaceId, SurfaceId)>>,
    /// Search smoke (`QWERTTY_TERM_SMOKE_SEARCH`): fill scrollback with 3
    /// markers, Cmd+F, type the needle, assert the counter reads 3, navigate,
    /// and assert Escape restores PTY input. See [`AppDelegate::run_search_smoke`].
    smoke_search: bool,
    /// Search smoke phase state: the tab + focused surface under test.
    search_state: RefCell<Option<(TabId, SurfaceId)>>,
    /// Selection smoke (`QWERTTY_TERM_SMOKE_SELECTION`): drive synthetic mouse
    /// gestures (double/triple click, drag, shift-extend, edge autoscroll)
    /// through the real event path and assert the selection text. See
    /// [`AppDelegate::run_selection_smoke`].
    smoke_selection: bool,
    /// Title smoke (`QWERTTY_TERM_SMOKE_TITLE`): feed OSC 2 titles into two
    /// tabs and assert per-tab window/tab titles + the ghost-emoji fallback.
    /// See [`AppDelegate::run_title_smoke`].
    smoke_title: bool,
    /// Quick-terminal smoke (`QWERTTY_TERM_SMOKE_QUICKTERM`): toggle the
    /// dropdown in/out and assert visibility, geometry, and a live shell. See
    /// [`AppDelegate::run_quickterm_smoke`].
    smoke_quickterm: bool,
    /// Bell smoke (`QWERTTY_TERM_SMOKE_BELL`): feed a BEL and assert the tab's
    /// 🔔 title indicator appears then clears on refocus. See
    /// [`AppDelegate::run_bell_smoke`].
    smoke_bell: bool,
    /// Mouse smoke (`QWERTTY_TERM_SMOKE_MOUSE`): assert the right-click context
    /// menu items + Split/Close actions. See [`AppDelegate::run_mouse_smoke`].
    smoke_mouse: bool,
    /// Clipboard smoke (`QWERTTY_TERM_SMOKE_CLIPBOARD`): paste-protection +
    /// selection-clear-on-typing. See [`AppDelegate::run_clipboard_smoke`].
    smoke_clipboard: bool,
    /// Window-state smoke (`QWERTTY_TERM_SMOKE_WINDOWSTATE`): assert the first
    /// window honors configured initial geometry. See
    /// [`AppDelegate::run_windowstate_smoke`].
    smoke_windowstate: bool,
    /// Notify smoke (`QWERTTY_TERM_SMOKE_NOTIFY`): assert OSC 9/777 desktop
    /// notifications reach the delivery seam. See
    /// [`AppDelegate::run_notify_smoke`].
    smoke_notify: bool,
    /// Command-finish smoke (`QWERTTY_TERM_SMOKE_NOTIFYCMD`): assert OSC 133
    /// command-finish notifications fire. See
    /// [`AppDelegate::run_notifycmd_smoke`].
    smoke_notifycmd: bool,
    /// Progress smoke (`QWERTTY_TERM_SMOKE_PROGRESS`): assert OSC 9;4 progress-
    /// bar state tracking. See [`AppDelegate::run_progress_smoke`].
    smoke_progress: bool,
    /// Confirm-close smoke (`QWERTTY_TERM_SMOKE_CONFIRMCLOSE`): assert
    /// confirm-close-surface gating. See [`AppDelegate::run_confirmclose_smoke`].
    smoke_confirmclose: bool,
    /// Resize smoke (`QWERTTY_TERM_SMOKE_RESIZE`): assert the resize overlay HUD.
    /// See [`AppDelegate::run_resize_smoke`].
    smoke_resize: bool,
    /// Image smoke (`QWERTTY_TERM_SMOKE_IMAGES`). See
    /// [`AppDelegate::run_images_smoke`].
    smoke_images: bool,
    /// Mouse-2 smoke (`QWERTTY_TERM_SMOKE_MOUSE2`): middle-click paste +
    /// focus-follows-mouse. See [`AppDelegate::run_mouse2_smoke`].
    smoke_mouse2: bool,
    /// Save-state smoke (`QWERTTY_TERM_SMOKE_SAVESTATE`): assert window-save-state
    /// wiring. See [`AppDelegate::run_savestate_smoke`].
    smoke_savestate: bool,
    /// Session smoke (`QWERTTY_TERM_SMOKE_SESSION`): capture/round-trip/restore
    /// the window-session tree. See [`AppDelegate::run_session_smoke`].
    smoke_session: bool,
    /// Word-chars smoke (`QWERTTY_TERM_SMOKE_WORDCHARS`): assert
    /// `selection-word-chars` + `click-repeat-interval` config wiring. See
    /// [`AppDelegate::run_wordchars_smoke`].
    smoke_wordchars: bool,
    /// Mouse-shift smoke (`QWERTTY_TERM_SMOKE_MOUSESHIFT`): assert
    /// `mouse-shift-capture` gates the shift-over-reporting selection override.
    /// See [`AppDelegate::run_mouseshift_smoke`].
    smoke_mouseshift: bool,
    /// Clear-copy smoke (`QWERTTY_TERM_SMOKE_CLEARCOPY`): assert
    /// `selection-clear-on-copy` clears on explicit copy but not copy-on-select.
    /// See [`AppDelegate::run_clearcopy_smoke`].
    smoke_clearcopy: bool,
    /// Window-chrome smoke (`QWERTTY_TERM_SMOKE_WINDOWCHROME`): assert
    /// `window-show-tab-bar` (tabbing mode), `window-subtitle` (NSWindow
    /// subtitle from cwd), and `window-new-tab-position` (new tab lands at the
    /// group end). See [`AppDelegate::run_windowchrome_smoke`].
    smoke_windowchrome: bool,
    /// The vsync-synced present clock (a `CADisplayLink` bound to the first
    /// window's display) when running interactively. Retained here so it isn't
    /// deallocated; `None` when the fallback combined `NSTimer` tick is used
    /// (GUI smokes, or no screen-backed window). See
    /// [`AppDelegate::start_display_link`].
    display_link: RefCell<Option<Retained<CADisplayLink>>>,
    /// The window that `display_link` belongs to, and when the link last fired.
    /// See [`AppDelegate::check_display_link`].
    display_link_window: RefCell<objc2::rc::Weak<NSWindow>>,
    display_link_fired: Cell<std::time::Instant>,
}

define_class!(
    // SAFETY: NSObject subclass; implements NSApplicationDelegate + a menu action
    // selector. No unsafe Drop.
    #[unsafe(super(NSObject))]
    #[name = "QwerttyTermAppDelegate"]
    #[ivars = DelegateIvars]
    #[thread_kind = MainThreadOnly]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            let mtm = self.mtm();
            let app = NSApplication::sharedApplication(mtm);

            // Menu bar.
            let menu = build_menu(mtm, self);
            app.setMainMenu(Some(&menu));

            self.follow_appearance(&app);

            // First window.
            self.ivars().controller.new_window();

            // Present pacing. Interactive runs split the tick: io-service on a
            // steady ~60Hz timer (background-safe: a background terminal must
            // keep answering pty queries), and render on a vsync-synced
            // CADisplayLink (smooth present, no judder on high-fps content). The
            // GUI smokes keep the deterministic combined ~60Hz NSTimer tick, as
            // does the fallback when there's no screen-backed window. (The
            // headless --offscreen-smoke never reaches this delegate.)
            let gui_smoke = self.ivars().smoke_geometry
                || self.ivars().smoke_tabkeys
                || self.ivars().smoke_splits
                || self.ivars().smoke_keybind
                || self.ivars().smoke_focus
                || !self.ivars().smoke_type.borrow().is_empty();
            if !gui_smoke && self.start_display_link() {
                    self.start_service_timer();
            } else {
                self.start_pace_timer();
            }

            // Geometry smoke: dump + assert window geometry across the
            // 1-tab→2-tab→1-tab transition, then exit. Takes precedence over the
            // other smokes (it exits itself). Then synthetic-input, then the
            // plain auto-exit.
            // tmux lifecycle smoke (`QWERTTY_TERM_SMOKE_TMUXLIFE`): drive the
            // app's *own* Cmd-T / close-tab actions against a real `tmux -CC`
            // and dump observable state at each step. Read from the env directly
            // rather than threading another bool through `run`'s signature.
            if std::env::var_os("QWERTTY_TERM_SMOKE_TMUXLIFE").is_some() {
                self.schedule_selector(3.0, sel!(ghosttyTmuxLifeSmoke:));
            }
            let has_geometry = self.ivars().smoke_geometry;
            let has_tabkeys = self.ivars().smoke_tabkeys;
            let has_splits = self.ivars().smoke_splits;
            let has_keybind = self.ivars().smoke_keybind;
            let has_focus = self.ivars().smoke_focus;
            let has_search = self.ivars().smoke_search;
            let has_selection = self.ivars().smoke_selection;
            let has_title = self.ivars().smoke_title;
            let has_quickterm = self.ivars().smoke_quickterm;
            let has_bell = self.ivars().smoke_bell;
            let has_mouse = self.ivars().smoke_mouse;
            let has_clipboard = self.ivars().smoke_clipboard;
            let has_windowstate = self.ivars().smoke_windowstate;
            let has_notify = self.ivars().smoke_notify;
            let has_notifycmd = self.ivars().smoke_notifycmd;
            let has_progress = self.ivars().smoke_progress;
            let has_confirmclose = self.ivars().smoke_confirmclose;
            let has_resize = self.ivars().smoke_resize;
            let has_images = self.ivars().smoke_images;
            let has_mouse2 = self.ivars().smoke_mouse2;
            let has_savestate = self.ivars().smoke_savestate;
            let has_session = self.ivars().smoke_session;
            let has_wordchars = self.ivars().smoke_wordchars;
            let has_mouseshift = self.ivars().smoke_mouseshift;
            let has_clearcopy = self.ivars().smoke_clearcopy;
            let has_windowchrome = self.ivars().smoke_windowchrome;
            let has_type = !self.ivars().smoke_type.borrow().is_empty();
            if has_splits {
                self.schedule_splits_smoke();
            } else if has_tabkeys {
                self.schedule_tabkeys_smoke();
            } else if has_keybind {
                self.schedule_keybind_smoke();
            } else if has_focus {
                self.schedule_focus_smoke();
            } else if has_search {
                self.schedule_search_smoke();
            } else if has_selection {
                self.schedule_selection_smoke();
            } else if has_title {
                self.schedule_title_smoke();
            } else if has_quickterm {
                self.schedule_quickterm_smoke();
            } else if has_bell {
                self.schedule_bell_smoke();
            } else if has_mouse {
                self.schedule_mouse_smoke();
            } else if has_clipboard {
                self.schedule_clipboard_smoke();
            } else if has_windowstate {
                self.schedule_windowstate_smoke();
            } else if has_notify {
                self.schedule_notify_smoke();
            } else if has_notifycmd {
                self.schedule_notifycmd_smoke();
            } else if has_progress {
                self.schedule_progress_smoke();
            } else if has_confirmclose {
                self.schedule_confirmclose_smoke();
            } else if has_resize {
                self.schedule_resize_smoke();
            } else if has_images {
                self.schedule_images_smoke();
            } else if has_mouse2 {
                self.schedule_mouse2_smoke();
            } else if has_savestate {
                self.schedule_savestate_smoke();
            } else if has_session {
                self.schedule_session_smoke();
            } else if has_wordchars {
                self.schedule_wordchars_smoke();
            } else if has_mouseshift {
                self.schedule_mouseshift_smoke();
            } else if has_clearcopy {
                self.schedule_clearcopy_smoke();
            } else if has_windowchrome {
                self.schedule_windowchrome_smoke();
            } else if has_geometry {
                self.schedule_geometry_smoke();
            } else if has_type {
                self.schedule_type_smoke();
            } else {
                // Smoke auto-exit.
                let smoke_ms = self.ivars().smoke_ms;
                if smoke_ms > 0 {
                    self.schedule_auto_exit(smoke_ms);
                }
            }

            // Claim frontmost/focus. `activate()` alone is the modern
            // *cooperative* form: when the binary is launched from a terminal
            // (no .app bundle, activation policy set programmatically), it
            // often does NOT steal key focus from the launching terminal, so
            // the window renders but hardware keystrokes never reach `keyDown:`
            // (the "I can see tabs but can't type" symptom). Forcibly take
            // focus so a terminal-launched build is typable.
            // Background (smoke) runs drive the app with synthetic events, so
            // skip claiming focus — otherwise every smoke yanks the developer's
            // keyboard away mid-run.
            if !crate::app::background_mode() {
                app.activate();
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
        }

        /// Cmd-Q, the menu, the Dock and other quit requests all come through here.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if self.ivars().controller.confirm_quit() {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last(&self, _app: &NSApplication) -> bool {
            // Honor `quit-after-last-window-closed` (default false on macOS).
            self.ivars().controller.quit_after_last_window_closed()
        }

        /// Opt into secure-coded window restoration (required on macOS 12+, else
        /// AppKit logs and disables restoration). Our restorable state is a single
        /// secure-coded `NSString` (JSON), decoded via `decodeObjectOfClass:`.
        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn supports_secure_restorable_state(&self, _app: &NSApplication) -> bool {
            true
        }
    }

    // `window-save-state`: the app delegate is each restorable window's
    // `restorationClass`. On relaunch AppKit calls this to re-provide the window;
    // rather than build a second window (the launch path already made one), we
    // reuse the active window and let its delegate's `didDecodeRestorableState`
    // refill the split content from `state`.
    unsafe impl NSWindowRestoration for AppDelegate {
        #[unsafe(method(restoreWindowWithIdentifier:state:completionHandler:))]
        fn restore_window(
            _identifier: &NSString,
            _state: &NSCoder,
            completion_handler: &block2::DynBlock<
                dyn Fn(*mut NSWindow, *mut objc2_foundation::NSError),
            >,
        ) {
            // AppKit drives restoration on the main thread.
            let Some(mtm) = MainThreadMarker::new() else {
                completion_handler.call((std::ptr::null_mut(), std::ptr::null_mut()));
                return;
            };
            // Reach the controller through the shared app delegate; hand back the
            // active (launch) window so AppKit associates the saved state with it
            // and then invokes `window:didDecodeRestorableState:` to rebuild.
            let window = NSApplication::sharedApplication(mtm)
                .delegate()
                .and_then(|d| d.downcast::<AppDelegate>().ok())
                .and_then(|d| d.ivars().controller.active_window_and_tab())
                .map(|(w, _tab)| w);
            match window {
                Some(w) => completion_handler
                    .call((Retained::as_ptr(&w) as *mut NSWindow, std::ptr::null_mut())),
                None => {
                    completion_handler.call((std::ptr::null_mut(), std::ptr::null_mut()))
                }
            }
        }
    }

    impl AppDelegate {
        /// Menu-item / key-equivalent action: recover the [`MenuAction`] from the
        /// sender's tag and dispatch it.
        #[unsafe(method(ghosttyMenuAction:))]
        fn menu_action(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            if let Some(action) = MenuAction::from_tag(tag) {
                self.ivars().controller.handle_action(action);
            }
        }

        /// The system switched between light and dark. AppKit can call this while the app is in the
        /// middle of something else, so the work waits for the run loop.
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&AnyObject>,
            _context: *mut std::ffi::c_void,
        ) {
            self.schedule_selector(0.0, sel!(qwerttyAppearanceChanged:));
        }

        #[unsafe(method(qwerttyAppearanceChanged:))]
        fn appearance_changed(&self, _timer: &AnyObject) {
            let app = NSApplication::sharedApplication(self.mtm());
            self.ivars().controller.update_system_color_scheme(&app);
        }

        /// Pace-timer callback (fallback): pump + render every tab.
        #[unsafe(method(ghosttyPaceTick:))]
        fn pace_tick(&self, _timer: &AnyObject) {
            self.ivars().controller.tick();
        }

        /// Service-timer callback: io-service only (no render). Paired with the
        /// display link, which renders. Runs regardless of window visibility.
        #[unsafe(method(ghosttyServiceTick:))]
        fn service_tick(&self, _timer: &AnyObject) {
            self.ivars().controller.tick_service();
            self.check_display_link();
        }

        /// Display-link callback: render/present every tab at vsync.
        #[unsafe(method(ghosttyRenderTick:))]
        fn render_tick(&self, _link: &AnyObject) {
            self.ivars().display_link_fired.set(std::time::Instant::now());
            self.ivars().controller.tick_render();
        }

        /// Smoke auto-exit callback.
        #[unsafe(method(ghosttyAutoExit:))]
        fn auto_exit(&self, _timer: &AnyObject) {
            // Nobody is there to answer.
            self.ivars().controller.set_close_confirm_hook(Some(true));
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        /// Synthetic-input smoke: deliver the scripted keystrokes now (the shell
        /// has had time to draw its prompt), then schedule the assertion.
        #[unsafe(method(ghosttyTypeSmokeSend:))]
        fn type_smoke_send(&self, _timer: &AnyObject) {
            self.run_type_smoke();
        }

        /// Synthetic-input smoke: read the active tab's screen and assert the
        /// typed command's output appeared, then exit 0/1.
        #[unsafe(method(ghosttyTypeSmokeCheck:))]
        fn type_smoke_check(&self, _timer: &AnyObject) {
            self.finish_type_smoke();
        }

        /// Geometry smoke, phase 1: dump/assert the 1-tab state, then open a
        /// second tab and schedule phase 2.
        #[unsafe(method(ghosttyGeomSmokeOneTab:))]
        fn geom_smoke_one_tab(&self, _timer: &AnyObject) {
            self.geometry_smoke_one_tab();
        }

        /// Geometry smoke, phase 2: dump/assert the 2-tab state, then close the
        /// second tab and schedule phase 3.
        #[unsafe(method(ghosttyGeomSmokeTwoTabs:))]
        fn geom_smoke_two_tabs(&self, _timer: &AnyObject) {
            self.geometry_smoke_two_tabs();
        }

        /// Geometry smoke, phase 3: dump/assert the back-to-1-tab state, then
        /// exit 0/1.
        #[unsafe(method(ghosttyGeomSmokeClosed:))]
        fn geom_smoke_closed(&self, _timer: &AnyObject) {
            self.geometry_smoke_closed();
        }

        /// Tab-keys smoke: run the whole chord sequence and exit 0/1.
        #[unsafe(method(ghosttyTabKeysSmoke:))]
        fn tabkeys_smoke(&self, _timer: &AnyObject) {
            self.run_tabkeys_smoke();
        }

        /// Splits smoke phase 1: build 3 panes, assert focus walk, write markers.
        #[unsafe(method(ghosttyTmuxLifeSmoke:))]
        fn tmuxlife_smoke(&self, _timer: &AnyObject) {
            if self.ivars().controller.run_tmuxlife_smoke() {
                self.schedule_selector(2.5, sel!(ghosttyTmuxLifeSmoke:));
            }
        }

        #[unsafe(method(ghosttySplitsSmoke:))]
        fn splits_smoke(&self, _timer: &AnyObject) {
            self.run_splits_smoke();
        }

        /// Splits smoke phase 2: assert isolation + resize + close-collapse, exit.
        #[unsafe(method(ghosttySplitsSmokeCheck:))]
        fn splits_smoke_check(&self, _timer: &AnyObject) {
            self.finish_splits_smoke();
        }

        /// Keybind smoke phase 1: drive shift+enter (the seeded `text:` binding)
        /// then a plain enter through the real window key path.
        #[unsafe(method(ghosttyKeybindSmoke:))]
        fn keybind_smoke(&self, _timer: &AnyObject) {
            self.run_keybind_smoke();
        }

        /// Keybind smoke phase 2: assert the pty round-trip and exit 0/1.
        #[unsafe(method(ghosttyKeybindSmokeCheck:))]
        fn keybind_smoke_check(&self, _timer: &AnyObject) {
            self.finish_keybind_smoke();
        }

        /// Focus smoke phase 1: split into 2 `cat -v` panes, enable mode 1004.
        #[unsafe(method(ghosttyFocusSmoke:))]
        fn focus_smoke(&self, _timer: &AnyObject) {
            self.run_focus_smoke();
        }

        /// Focus smoke phase 2: focus-switch, assert focus-in/out bytes, exit.
        #[unsafe(method(ghosttyFocusSmokeCheck:))]
        fn focus_smoke_check(&self, _timer: &AnyObject) {
            self.finish_focus_smoke();
        }

        /// Search smoke phase 1: fill scrollback with markers, Cmd+F, type the
        /// needle.
        #[unsafe(method(ghosttySearchSmoke:))]
        fn search_smoke(&self, _timer: &AnyObject) {
            self.run_search_smoke();
        }

        /// Search smoke phase 2: assert counter + navigation + escape-restores-
        /// input, exit.
        #[unsafe(method(ghosttySearchSmokeCheck:))]
        fn search_smoke_check(&self, _timer: &AnyObject) {
            self.finish_search_smoke();
        }

        /// Selection smoke: drive the synthetic mouse gestures and exit 0/1.
        #[unsafe(method(ghosttySelectionSmoke:))]
        fn selection_smoke(&self, _timer: &AnyObject) {
            self.run_selection_smoke();
        }

        /// Title smoke: feed OSC 2 titles per tab, assert, and exit 0/1.
        #[unsafe(method(ghosttyTitleSmoke:))]
        fn title_smoke(&self, _timer: &AnyObject) {
            self.run_title_smoke();
        }

        /// Quick-terminal smoke: toggle the dropdown in/out, assert, exit 0/1.
        #[unsafe(method(ghosttyQuickTermSmoke:))]
        fn quickterm_smoke(&self, _timer: &AnyObject) {
            self.run_quickterm_smoke();
        }

        /// Bell smoke: feed a BEL, assert the title indicator, exit 0/1.
        #[unsafe(method(ghosttyBellSmoke:))]
        fn bell_smoke(&self, _timer: &AnyObject) {
            self.run_bell_smoke();
        }

        /// Mouse smoke: assert the context menu + split/close, exit 0/1.
        #[unsafe(method(ghosttyMouseSmoke:))]
        fn mouse_smoke(&self, _timer: &AnyObject) {
            self.run_mouse_smoke();
        }

        /// Clipboard smoke: paste-protection + selection-clear, exit 0/1.
        #[unsafe(method(ghosttyClipboardSmoke:))]
        fn clipboard_smoke(&self, _timer: &AnyObject) {
            self.run_clipboard_smoke();
        }

        /// Window-state smoke: assert initial geometry, exit 0/1.
        #[unsafe(method(ghosttyWindowStateSmoke:))]
        fn windowstate_smoke(&self, _timer: &AnyObject) {
            self.run_windowstate_smoke();
        }

        /// Notify smoke: assert OSC 9/777 desktop notifications deliver, exit 0/1.
        #[unsafe(method(ghosttyNotifySmoke:))]
        fn notify_smoke(&self, _timer: &AnyObject) {
            self.run_notify_smoke();
        }

        /// Command-finish smoke: assert OSC 133 command-finish notifies, exit 0/1.
        #[unsafe(method(ghosttyNotifyCmdSmoke:))]
        fn notifycmd_smoke(&self, _timer: &AnyObject) {
            self.run_notifycmd_smoke();
        }

        /// Progress smoke: assert OSC 9;4 progress-bar state tracking, exit 0/1.
        #[unsafe(method(ghosttyProgressSmoke:))]
        fn progress_smoke(&self, _timer: &AnyObject) {
            self.run_progress_smoke();
        }

        /// Confirm-close smoke: assert confirm-close-surface gating, exit 0/1.
        #[unsafe(method(ghosttyConfirmCloseSmoke:))]
        fn confirmclose_smoke(&self, _timer: &AnyObject) {
            self.run_confirmclose_smoke();
        }

        /// Resize smoke: assert the resize overlay HUD, exit 0/1.
        #[unsafe(method(ghosttyResizeSmoke:))]
        fn resize_smoke(&self, _timer: &AnyObject) {
            self.run_resize_smoke();
        }

        /// Image smoke: Kitty images reach the screen, exit 0/1.
        #[unsafe(method(ghosttyImagesSmoke:))]
        fn images_smoke(&self, _timer: &AnyObject) {
            self.run_images_smoke();
        }

        /// Mouse-2 smoke: middle-click paste + focus-follows-mouse, exit 0/1.
        #[unsafe(method(ghosttyMouse2Smoke:))]
        fn mouse2_smoke(&self, _timer: &AnyObject) {
            self.run_mouse2_smoke();
        }

        /// Save-state smoke: assert window-save-state wiring, exit 0/1.
        #[unsafe(method(ghosttySaveStateSmoke:))]
        fn savestate_smoke(&self, _timer: &AnyObject) {
            self.run_savestate_smoke();
        }

        /// Session smoke: capture/round-trip/restore the window-session tree,
        /// exit 0/1.
        #[unsafe(method(ghosttySessionSmoke:))]
        fn session_smoke(&self, _timer: &AnyObject) {
            self.run_session_smoke();
        }

        /// Word-chars smoke: assert selection-word-chars + click-repeat-interval
        /// config wiring, exit 0/1.
        #[unsafe(method(ghosttyWordCharsSmoke:))]
        fn wordchars_smoke(&self, _timer: &AnyObject) {
            self.run_wordchars_smoke();
        }

        /// Mouse-shift smoke: assert mouse-shift-capture gating, exit 0/1.
        #[unsafe(method(ghosttyMouseShiftSmoke:))]
        fn mouseshift_smoke(&self, _timer: &AnyObject) {
            self.run_mouseshift_smoke();
        }

        /// Clear-copy smoke: assert selection-clear-on-copy, exit 0/1.
        #[unsafe(method(ghosttyClearCopySmoke:))]
        fn clearcopy_smoke(&self, _timer: &AnyObject) {
            self.run_clearcopy_smoke();
        }

        /// Window-chrome smoke: assert window-show-tab-bar / window-subtitle /
        /// window-new-tab-position wiring, exit 0/1.
        #[unsafe(method(ghosttyWindowChromeSmoke:))]
        fn windowchrome_smoke(&self, _timer: &AnyObject) {
            self.run_windowchrome_smoke();
        }
    }
);

impl AppDelegate {
    /// Create the delegate.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mtm: MainThreadMarker,
        controller: Controller,
        smoke_ms: u64,
        smoke_type: String,
        smoke_geometry: bool,
        smoke_tabkeys: bool,
        smoke_splits: bool,
        smoke_keybind: bool,
        smoke_focus: bool,
        smoke_search: bool,
        smoke_selection: bool,
        smoke_title: bool,
        smoke_quickterm: bool,
        smoke_bell: bool,
        smoke_mouse: bool,
        smoke_clipboard: bool,
        smoke_windowstate: bool,
        smoke_notify: bool,
        smoke_notifycmd: bool,
        smoke_progress: bool,
        smoke_confirmclose: bool,
        smoke_resize: bool,
        smoke_images: bool,
        smoke_mouse2: bool,
        smoke_savestate: bool,
        smoke_session: bool,
        smoke_wordchars: bool,
        smoke_mouseshift: bool,
        smoke_clearcopy: bool,
        smoke_windowchrome: bool,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars {
            controller,
            smoke_ms,
            smoke_type: RefCell::new(smoke_type),
            smoke_geometry,
            smoke_tabkeys,
            smoke_splits,
            splits_state: RefCell::new(None),
            smoke_keybind,
            smoke_focus,
            focus_state: RefCell::new(None),
            smoke_search,
            search_state: RefCell::new(None),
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
            display_link: RefCell::new(None),
            display_link_window: RefCell::default(),
            display_link_fired: Cell::new(std::time::Instant::now()),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn mtm(&self) -> MainThreadMarker {
        MainThreadMarker::from(self)
    }
}

/// Build the full menu bar (App / Shell / Edit / View) from [`MenuAction`],
/// wiring each item's Cmd-key equivalent + target/action to the delegate.
fn build_menu(mtm: MainThreadMarker, target: &AppDelegate) -> Retained<NSMenu> {
    let main = NSMenu::new(mtm);

    for top in TopMenu::ALL {
        let item = NSMenuItem::new(mtm);
        let submenu = NSMenu::new(mtm);
        submenu.setTitle(&NSString::from_str(top.title()));

        for action in MenuAction::ALL {
            if action.menu() != top {
                continue;
            }
            let title = NSString::from_str(action.title());
            let key = NSString::from_str(&action.key_equivalent().to_string());
            let menu_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &title,
                    Some(sel!(ghosttyMenuAction:)),
                    &key,
                )
            };
            unsafe {
                menu_item.setTag(action.tag());
                menu_item.setTarget(Some(target));
                // Every item carries Command; the tab-cycling items add Shift
                // (standard macOS Cmd-Shift-]/[ ).
                let mut mask = NSEventModifierFlags::Command;
                if action.key_equivalent_shift() {
                    mask |= NSEventModifierFlags::Shift;
                }
                menu_item.setKeyEquivalentModifierMask(mask);
            }
            submenu.addItem(&menu_item);
        }

        item.setSubmenu(Some(&submenu));
        main.addItem(&item);
    }

    main
}

/// Run the app: build the controller + delegate, set the activation policy, and
/// enter the run loop. `smoke_ms > 0` schedules an auto-exit for the launch
/// smoke test; a non-empty `smoke_type` instead runs the synthetic-input smoke
/// (type the string through the real keyDown path, assert its round-trip, exit);
/// `smoke_geometry` instead runs the tab-strip geometry smoke (dump + assert the
/// window geometry across the 1-tab→2-tab→1-tab transition, exit);
/// `smoke_tabkeys` instead runs the tab-navigation keybind smoke (open 3 tabs,
/// drive the built-in tab chords via real `performKeyEquivalent:` events, assert
/// the active-tab index after each, exit); `smoke_splits` instead runs the
/// splits smoke (split right + down into 3 panes, assert isolated shells,
/// directional focus, divider resize, and close-collapse, exit); `smoke_keybind`
/// instead runs the keybind smoke (seed the maintainer's shift+enter `text:`
/// binding, drive shift+enter + plain enter through the real key path, assert
/// the pty round-trip, exit); `smoke_focus` instead runs the per-pane
/// focus-reporting smoke (two `cat -v` panes with mode 1004 on; focus-switch and
/// assert focus-in/out bytes reach the right ptys, exit). Returns after the run
/// loop exits.
#[allow(clippy::too_many_arguments)]
pub fn run(
    config: &crate::config::Config,
    smoke_ms: u64,
    smoke_type: String,
    smoke_geometry: bool,
    smoke_tabkeys: bool,
    smoke_splits: bool,
    smoke_keybind: bool,
    smoke_focus: bool,
    smoke_search: bool,
    smoke_selection: bool,
    smoke_title: bool,
    smoke_quickterm: bool,
    smoke_bell: bool,
    smoke_mouse: bool,
    smoke_clipboard: bool,
    smoke_windowstate: bool,
    smoke_notify: bool,
    smoke_notifycmd: bool,
    smoke_progress: bool,
    smoke_confirmclose: bool,
    smoke_resize: bool,
    smoke_images: bool,
    smoke_mouse2: bool,
    smoke_savestate: bool,
    smoke_session: bool,
    smoke_wordchars: bool,
    smoke_mouseshift: bool,
    smoke_clearcopy: bool,
    smoke_windowchrome: bool,
) {
    let mtm = MainThreadMarker::new().expect("run() must be called on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // Accessory keeps the app out of the Dock and off the foreground, so a smoke
    // run renders on the windowserver without becoming the active application.
    app.setActivationPolicy(if background_mode() {
        NSApplicationActivationPolicy::Accessory
    } else {
        NSApplicationActivationPolicy::Regular
    });

    let controller = Controller::new(config, mtm);
    let delegate = AppDelegate::new(
        mtm,
        controller,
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
    let object = ProtocolObject::from_ref(&*delegate);
    app.setDelegate(Some(object));

    app.run();
}

#[cfg(test)]
mod tests {
    use super::lock_or_recover;
    use super::selection::arrow_key_bytes;
    use super::url_at_cell;
    use crate::engine::Engine;
    use std::sync::{Arc, Mutex};

    #[test]
    fn url_at_cell_resolves_osc8_and_regex_urls() {
        use qwertty_term_vt::stream::{Stream, TerminalHandler};
        use qwertty_term_vt::terminal::{Options, Terminal};

        // Row 0: an OSC8 link over "ab" → then a plain "http://x.io" (regex).
        let term = Terminal::new(Options {
            cols: 40,
            rows: 2,
            ..Default::default()
        });
        let mut stream = Stream::new(TerminalHandler::new(term));
        stream.feed(b"\x1b]8;;https://osc8.test\x1b\\ab\x1b]8;;\x1b\\ http://x.io");
        let snap = stream.handler.terminal.snapshot_window(0);

        // OSC8 cells (col 0-1) resolve to the OSC8 URI (not the visible text).
        assert_eq!(
            url_at_cell(&snap.window, 0, 0, true).as_deref(),
            Some("https://osc8.test")
        );
        assert_eq!(
            url_at_cell(&snap.window, 1, 0, true).as_deref(),
            Some("https://osc8.test")
        );

        // The plain URL starts at col 3 ("ab" + space). Any column inside it
        // resolves to the detected URL span text.
        let http_col = 3 + "http:".len(); // a column inside "http://x.io"
        assert_eq!(
            url_at_cell(&snap.window, http_col, 0, true).as_deref(),
            Some("http://x.io")
        );

        // The separating space (col 2) is over neither link.
        assert_eq!(url_at_cell(&snap.window, 2, 0, true), None);

        // With `link-osc8 = false` only the detected URL is left.
        assert_eq!(url_at_cell(&snap.window, 0, 0, false), None);
        assert_eq!(
            url_at_cell(&snap.window, http_col, 0, false).as_deref(),
            Some("http://x.io")
        );
    }

    #[test]
    fn a_click_opens_the_whole_of_a_url_that_is_partly_out_of_view() {
        let mut engine = Engine::new(10, 2);
        engine.write(b"http://a.test/long/path?q=1 ok\r\nend");
        // The lines of the URL are three rows, and "end" is the fourth.
        let click = |col, row, offset| {
            let (rows, row) = engine.line_at(col, row, offset)?;
            url_at_cell(&rows, col, row, true)
        };
        let url = Some("http://a.test/long/path?q=1".to_string());
        assert_eq!(click(0, 0, 0), url); // Only its last row is in view.
        assert_eq!(click(5, 1, 2), url); // Only its first two rows are.
        assert_eq!(click(8, 0, 0), None);
        assert_eq!(click(0, 1, 0), None);
    }

    #[test]
    fn arrow_key_bytes_match_upstream_alternate_scroll_sequences() {
        // Normal mode (DECCKM off): CSI A / CSI B.
        assert_eq!(arrow_key_bytes(true, false), b"\x1b[A");
        assert_eq!(arrow_key_bytes(false, false), b"\x1b[B");
        // Application mode (DECCKM on): SS3 A / SS3 B.
        assert_eq!(arrow_key_bytes(true, true), b"\x1bOA");
        assert_eq!(arrow_key_bytes(false, true), b"\x1bOB");
    }

    #[test]
    fn write_temp_text_file_round_trips_and_is_unique() {
        let a = super::write_temp_text_file("hello scrollback\n", "test").expect("write a");
        let b = super::write_temp_text_file("second", "test").expect("write b");
        assert_ne!(a, b, "each call gets a unique path");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "hello scrollback\n");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "second");
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    #[test]
    fn compose_window_title_forces_over_osc_and_applies_decorations() {
        use super::compose_window_title;

        // A configured `title` wins over the program's OSC title.
        assert_eq!(
            compose_window_title(Some("Build"), Some("vim"), true, false, false),
            "Build"
        );
        // Without a forced title, the OSC title is used.
        assert_eq!(
            compose_window_title(None, Some("vim"), true, false, false),
            "vim"
        );
        // Neither, after the grace → ghost; before the grace → app name.
        assert_eq!(compose_window_title(None, None, true, false, false), "👻");
        assert_eq!(
            compose_window_title(None, None, false, false, false),
            "qwertty-term"
        );
        // Bell prefix + password suffix decorate the chosen base (even a forced one).
        assert_eq!(
            compose_window_title(Some("Build"), None, true, true, true),
            "🔔 Build 🔒"
        );
        // An empty OSC title is ignored (falls through to the fallback).
        assert_eq!(
            compose_window_title(None, Some(""), true, false, false),
            "👻"
        );
    }

    /// `cursor-color` seeds the engine's startup cursor color, overriding the
    /// theme's (here: no theme, so it overrides the default UNSET). A later OSC 12
    /// from the running program still wins through the same dynamic-color path.
    #[test]
    fn cursor_color_config_seeds_startup_colors() {
        let mut config = crate::config::Config::default();
        // No theme → default colors; without the override the cursor is UNSET.
        assert!(super::resolve_colors(&config).0.cursor.get().is_none());

        config.cursor_color = Some("#ff8800".to_string());
        let (colors, _) = super::resolve_colors(&config);
        assert_eq!(
            colors.cursor.get(),
            Some(qwertty_term_vt::color::Rgb::new(0xff, 0x88, 0x00))
        );
    }

    /// `background`/`foreground` seed the startup colors, and a pair of
    /// `selection-*` overrides produces explicit selection colors.
    #[test]
    fn color_config_seeds_startup_and_selection_colors() {
        use qwertty_term_vt::color::Rgb;
        let mut config = crate::config::Config::default();
        // No theme, no overrides → bg/fg UNSET and selection inverts.
        let (colors, selection) = super::resolve_colors(&config);
        assert!(colors.background.get().is_none());
        assert!(colors.foreground.get().is_none());
        assert!(matches!(selection, super::SelectionColors::Inverse));

        config.background = Some("#101010".to_string());
        config.foreground = Some("#eeeeee".to_string());
        config.selection_background = Some("#334455".to_string());
        config.selection_foreground = Some("#ffffff".to_string());
        let (colors, selection) = super::resolve_colors(&config);
        assert_eq!(colors.background.get(), Some(Rgb::new(0x10, 0x10, 0x10)));
        assert_eq!(colors.foreground.get(), Some(Rgb::new(0xee, 0xee, 0xee)));
        match selection {
            super::SelectionColors::Explicit { bg, fg } => {
                assert_eq!(bg, Rgb::new(0x33, 0x44, 0x55));
                assert_eq!(fg, Rgb::new(0xff, 0xff, 0xff));
            }
            super::SelectionColors::Inverse => panic!("expected explicit selection colors"),
        }
    }

    /// `palette` entries override specific indices of the startup palette.
    #[test]
    fn palette_config_overrides_startup_palette_entries() {
        use qwertty_term_vt::color::Rgb;
        let config = crate::config::Config {
            palette: vec!["0=#1e1e2e".to_string(), "15=#ffffff".to_string()],
            ..Default::default()
        };
        let (colors, _) = super::resolve_colors(&config);
        assert_eq!(colors.palette.current[0], Rgb::new(0x1e, 0x1e, 0x2e));
        assert_eq!(colors.palette.current[15], Rgb::new(0xff, 0xff, 0xff));
    }

    /// Poison resilience (app-hardening): reproduce the field-observed cascade —
    /// a thread panics while holding one surface's engine lock, poisoning it —
    /// and assert (1) recovering that lock does NOT panic (the app survives), (2)
    /// the poison is observed so the owning surface can be marked dead, (3) the
    /// recovered engine's state is still readable for a final render, and (4) a
    /// *second* surface's engine (a separate `Arc<Mutex<Engine>>`) is entirely
    /// unaffected — it locks cleanly and keeps working.
    ///
    /// This exercises the exact mechanism `Surface::engine` uses
    /// (`lock_or_recover` → `PoisonError::into_inner` + a dead flag). The full
    /// `Controller`/`Surface` path additionally needs AppKit (`TerminalView`) and
    /// a live pty, so the controller-survives-and-banners assertion is covered by
    /// the windowed splits smoke; this unit test pins the resilience primitive.
    #[test]
    fn poisoned_engine_lock_degrades_to_dead_surface_not_dead_app() {
        // Two independent surfaces' engines (the real per-surface sharing shape).
        let crashed: Arc<Mutex<Engine>> = Arc::new(Mutex::new(Engine::new(20, 3)));
        let survivor: Arc<Mutex<Engine>> = Arc::new(Mutex::new(Engine::new(20, 3)));

        // Seed distinct content, then poison ONLY the first engine's lock by
        // panicking a spawned thread while it holds the guard (exactly what the
        // io-reader/parse thread did in the field).
        {
            let mut e = crashed.lock().unwrap();
            e.write(b"crashed-pane");
        }
        {
            let mut e = survivor.lock().unwrap();
            e.write(b"live-pane");
        }
        let poisoner = {
            let crashed = Arc::clone(&crashed);
            std::thread::spawn(move || {
                let _guard = crashed.lock().unwrap();
                panic!("simulated parse-thread crash while holding the engine lock");
            })
        };
        // The spawned thread panics; joining it returns Err but must not unwind
        // into us — the main thread stays alive, mirroring the app surviving.
        assert!(
            poisoner.join().is_err(),
            "poisoner thread should have panicked"
        );

        // (1)+(2): recovering the poisoned lock does not panic and reports the
        // poison, so the owning surface would be marked dead.
        let (crashed_guard, was_poisoned) = lock_or_recover(&crashed);
        assert!(
            was_poisoned,
            "the crashed surface's lock must be observed as poisoned (→ mark dead)"
        );
        // (3): its engine state is still readable for the final render / banner.
        assert!(
            crashed_guard.screen_dump().contains("crashed-pane"),
            "the recovered engine must still be readable for a final render"
        );
        drop(crashed_guard);

        // (4): the OTHER surface's engine is untouched — it locks cleanly (not
        // poisoned) and keeps working, proving the crash did not cascade.
        let (mut survivor_guard, survivor_poisoned) = lock_or_recover(&survivor);
        assert!(
            !survivor_poisoned,
            "an unrelated surface's lock must remain healthy after another's crash"
        );
        assert!(survivor_guard.screen_dump().contains("live-pane"));
        // And it can still accept new output — a live, working pane. Use a fresh
        // line so the short 20-col grid doesn't wrap the marker.
        survivor_guard.write(b"\r\nok");
        assert!(survivor_guard.screen_dump().contains("ok"));
    }
}
