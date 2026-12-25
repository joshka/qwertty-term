//! The terminal `NSView`: hosts the render layer and conforms to
//! `NSTextInputClient` for the full macOS keyDown → `interpretKeyEvents` →
//! `insertText`/`setMarkedText` input dance (chunk R5).
//!
//! Structure follows the spike's `GhosttySpikeInputView`
//! (`spikes/appkit-input/src/view.rs`), promoted to production: the view backs
//! its `layer` with the renderer's [`IOSurfaceLayer`], accepts first responder,
//! and routes every encoded keystroke to the owning tab's PTY via the shared
//! [`Controller`]. [`Surface`](crate::app) reads the composing text for each frame,
//! and the IME committed-text path sends composed text to the PTY.
//!
//! The view holds a `*const` back-reference to the [`Controller`] and its own
//! [`TabId`]; both are only touched on the main thread (AppKit guarantees
//! keyDown/draw run there), so the raw pointer is sound.

#![cfg(target_os = "macos")]

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSCursor, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSTextInputClient, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSDictionary, NSNumber, NSPoint, NSRange,
    NSRangePointer, NSRect, NSSize, NSString, NSUInteger, NSUserDefaults,
};
use objc2_quartz_core::{CALayer, kCAGravityBottomLeft};

use crate::app::Controller;
use crate::input::events::{PressedKeys, key_down_events, modifier_is_up};
use crate::input::keymap::key_from_macos_keycode;
use crate::input::mouse::button_from_appkit;
use crate::input::preedit::{CursorPlace, KeyDownResult, Preedit};
use crate::input::surrogates::Surrogates;
use crate::input::translate::{RawKeyEvent, text_of_characters};
use crate::keybind::Chord;
use crate::splits::SurfaceId;
use crate::tabkeys::TabMods;
use crate::tabs::TabId;

/// Interior state for the terminal input view.
pub struct Ivars {
    /// Preedit / marked-text state machine.
    preedit: RefCell<Preedit>,
    /// Where the last frame has the cursor.
    cursor_place: Cell<Option<CursorPlace>>,
    /// Half of a character that Unicode Hex Input is sending.
    surrogates: RefCell<Surrogates>,
    /// The keys that are down and that the program knows about.
    pressed: RefCell<PressedKeys>,
    /// The tab this view renders/inputs for.
    tab: TabId,
    /// The surface (pane) this view *is* — one `TerminalView` per split pane.
    /// Keystrokes/mouse route to exactly this surface, so a split tab's input
    /// isolation is automatic: only the first-responder view (the focused pane)
    /// receives events.
    surface: SurfaceId,
    /// Back-reference to the shared controller. Main-thread-only access.
    controller: *const Controller,
    /// The render layer hosted by this view (also assigned as `self.layer`).
    layer: Retained<qwertty_term_renderer::metal::IOSurfaceLayer>,
}

define_class!(
    // SAFETY:
    // - Superclass `NSView` has no subclassing requirement we violate: we add an
    //   ivar and implement key handling + `NSTextInputClient`.
    // - No `Drop` touches the objc runtime unsafely.
    #[unsafe(super(NSView))]
    #[name = "QwerttyTermTerminalView"]
    #[ivars = Ivars]
    #[thread_kind = MainThreadOnly]
    pub struct TerminalView;

    impl TerminalView {
        /// `keyDown:` — mirror upstream's structure: open the accumulator so IME
        /// `insertText` accumulates, run `interpretKeyEvents` (which drives the
        /// input context / dead-key / IME callbacks), then encode.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // `mouse-hide-while-typing`: hide the cursor until the next mouse
            // move (AppKit auto-reveals it). Cheap; gated on the config.
            self.maybe_hide_cursor_while_typing();

            let mut raw = raw_from_nsevent(event, KeyKind::Down);

            // User `text:` keybinds intercept HERE, before `interpretKeyEvents`
            // and the encoder — the same "before the encoder" discipline the tab
            // / split chords use in `performKeyEquivalent:`, but for chords like
            // `shift+enter` that reliably arrive as `keyDown:` (not key
            // equivalents). A matched binding sends its literal bytes and
            // consumes the event, so e.g. `shift+enter=text:\x1b\r` sends ESC CR
            // instead of the IME/encoder's plain CR. Only exact-match chords
            // resolve, so unbound keys fall straight through unchanged.
            if self.try_handle_text_keybind(event) {
                return;
            }
            // AppKit doesn't offer every key to `performKeyEquivalent:`, for example Shift with an
            // arrow key. During a composition those keys are for the input method.
            let is_composing = self.ivars().preedit.borrow().is_composing();
            if !is_composing
                && (self.try_handle_keybind_sequence(event) || self.try_handle_keybind_chord(event))
            {
                return;
            }

            // AppKit must not see an Option that acts as Alt, or it would type a character such as
            // `∫` or start an accent. In all other cases it has to be the same event, which Korean
            // input needs (upstream `keyDown`).
            let without_option = self
                .with_controller(|c| c.option_is_alt(&raw))
                .unwrap_or(false)
                .then(|| event_without_option(event))
                .flatten();
            if let Some(event) = &without_option {
                raw.text = text_from_nsevent(event);
            }

            let input_source_before = {
                let mut preedit = self.ivars().preedit.borrow_mut();
                preedit.begin_key_event();
                (!preedit.is_composing()).then(input_source_id)
            };

            // SAFETY: standard NSResponder call on the main thread.
            unsafe {
                let events = NSArray::from_slice(&[without_option.as_deref().unwrap_or(event)]);
                let _: () = msg_send![self, interpretKeyEvents: &*events];
            }

            let result = self.ivars().preedit.borrow_mut().end_key_event();
            // A key that switched the keyboard layout was for the input method.
            if input_source_before.is_some_and(|before| before != input_source_id()) {
                return;
            }
            if result == KeyDownResult::Composing {
                let (tab, surface) = (self.ivars().tab, self.ivars().surface);
                self.with_controller(|c| c.composing_in_surface(tab, surface));
            }
            let events = key_down_events(&raw, result);
            self.ivars().pressed.borrow_mut().key_down(&raw, &events);
            for event in &events {
                self.encode_key(event);
            }
        }

        /// `keyUp:`. Programs can ask for key releases with the kitty keyboard protocol.
        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            // Events that the search field doesn't use end up here too.
            if self.is_first_responder() && self.ivars().pressed.borrow_mut().key_up(event.keyCode())
            {
                self.encode_key(&raw_from_nsevent(event, KeyKind::Up));
            }
        }

        /// `flagsChanged:`, a press or release of a modifier key.
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            if !self.is_first_responder() {
                return;
            }
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            let mods = mods_from_flags(event.modifierFlags());
            self.with_controller(|c| c.hover_links(tab, surface, mods));
            if self.ivars().preedit.borrow().is_composing() {
                return;
            }
            let mut raw = raw_from_nsevent(event, KeyKind::Modifier);
            if let Some(is_up) = modifier_is_up(&raw) {
                raw.is_up = is_up;
                self.encode_key(&raw);
            }
        }

        /// `performKeyEquivalent:` — intercept the built-in tab-navigation
        /// chords *before* `keyDown:` and the PTY encoder ever see them.
        ///
        /// This is the interception point (not `keyDown:`) for two reasons that
        /// the task's correctness notes call out:
        ///
        /// 1. On macOS, `ctrl+tab` / `ctrl+shift+tab` are frequently consumed as
        ///    key equivalents (or by the window's tab group) and never reach
        ///    `keyDown:`. `performKeyEquivalent:` runs earlier in the responder
        ///    chain and reliably catches them.
        /// 2. Returning `true` tells AppKit the event is fully handled, so it is
        ///    NOT forwarded to `keyDown:` → the encoder. That is exactly what
        ///    keeps `ctrl+tab` from ever sending `\t` / a CSI-u sequence to the
        ///    shell (real Ghostty consumes these chords).
        ///
        /// Crucially, the keybind `Set` only matches the *exact* bound chords, so
        /// plain Tab, Shift+Tab, and Ctrl+I do not resolve here: we return `false`
        /// and AppKit proceeds to `keyDown:` → the encoder unchanged.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // While the search field is being edited its field editor is first
            // responder. Keep it behaving like a standard macOS text box: forward
            // the standard editing chords (Cmd+A/C/X/V/Z) to the field editor and
            // let everything else — typing, arrows, and the user's own system
            // Ctrl-emacs bindings — fall through untouched, instead of letting the
            // terminal's keybind chords steal them (Cmd+C would copy the terminal
            // selection, Cmd+V would paste into the shell, Ctrl+A could trip a
            // leader). The search-navigation chords still resolve normally.
            if let Some(editor) = self.focused_field_editor() {
                self.perform_field_editor_key_equivalent(event, &editor)
            } else if !self.is_first_responder() {
                // AppKit asks every pane of a split in turn, not only the one with the focus.
                false
            } else {
                // Leader-key sequences (`ctrl+a>c`) get first crack: a leader key,
                // or any key while a sequence is in progress, is consumed here.
                // Only when the key is not sequence-related do we fall to the
                // single-chord lookup (search / split / tab), which must fire
                // whether the search field or the terminal is first responder.
                self.try_handle_keybind_sequence(event) || self.try_handle_keybind_chord(event)
            }
        }

        /// Accept first responder so we receive key events.
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// The view draws via its layer (no `drawRect:`).
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        /// Flip the coordinate system so (0,0) is top-left, matching terminal
        /// mouse-report pixel space (and the render grid's row order).
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            // Click focuses this pane first (so a click on an unfocused split
            // both focuses it and starts any selection/mouse-report there), then
            // routes the press. Focusing makes this view the first responder, so
            // subsequent keystrokes go to this pane.
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            self.with_controller(|c| c.focus_surface_in_tab(tab, surface));
            self.route_mouse(event, MouseKind::Down);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Up);
        }

        /// The middle button and the buttons on the side of a mouse. If the program doesn't get
        /// the mouse, the middle button runs `middle-click-action`.
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            let reporting = self.is_for_program(event);
            if reporting {
                self.route_mouse(event, MouseKind::Down);
            } else if event.buttonNumber() == 2 {
                self.with_controller(|c| {
                    c.focus_surface_in_tab(tab, surface);
                    c.middle_click(tab, surface);
                });
            }
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Up);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Move);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Drag);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Drag);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            self.with_controller(|c| c.mouse_left(tab, surface));
        }

        /// The mouse entered this pane's view. With `focus-follows-mouse`, focus this pane, but only
        /// in the key window. A no-op if it's already focused.
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Move);
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            let follows = self
                .with_controller(|c| c.focus_follows_mouse())
                .unwrap_or(false);
            let is_key = self.window().is_some_and(|window| window.isKeyWindow());
            if follows && is_key {
                self.with_controller(|c| c.focus_surface_in_tab(tab, surface));
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            // When the program is capturing the mouse, a right-click belongs to
            // it — report it and skip any app-side action.
            let reporting = self.is_for_program(event);
            if reporting {
                self.route_mouse(event, MouseKind::Down);
                return;
            }
            // AppKit shows the menu, but only from its own version of this method,
            // which asks `menuForEvent:` for it.
            let action = self.with_controller(|c| c.right_click_action());
            if action.unwrap_or_default() == crate::context_menu::RightClickAction::ContextMenu {
                // SAFETY: the superclass has this method, with the same signature.
                let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
                return;
            }
            // Focus this pane, then run the direct right-click action
            // (paste/copy/copy-or-paste). `ignore` is a no-op.
            self.with_controller(|c| {
                c.focus_surface_in_tab(tab, surface);
                c.right_click_direct(tab, surface);
            });
        }

        /// AppKit asks for the context menu in its `rightMouseDown:`, and before a
        /// ctrl+left-click, which it then doesn't send if there is a menu.
        /// Return the pane's menu only when `right-click-action = context-menu`
        /// and the program isn't capturing the mouse.
        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            use crate::context_menu::RightClickAction;
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            let action = self
                .with_controller(|c| c.right_click_action())
                .unwrap_or_default();
            let reporting = self.is_for_program(event);
            // Single tail expression (the method_id macro rewrites the return,
            // so avoid early `return None`).
            if action == RightClickAction::ContextMenu && !reporting {
                let has_selection = self
                    .with_controller(|c| c.surface_has_selection(tab, surface))
                    .unwrap_or(false);
                Some(self.build_context_menu(has_selection))
            } else {
                None
            }
        }

        /// Context-menu item click: recover the [`ContextAction`] from the
        /// sender's tag and run it against this pane.
        ///
        /// [`ContextAction`]: crate::context_menu::ContextAction
        #[unsafe(method(ghosttyContextMenuAction:))]
        fn context_menu_action(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            let Some(action) = crate::context_menu::ContextAction::from_tag(tag) else {
                return;
            };
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            self.with_controller(|c| c.context_menu_action(tab, surface, action));
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Up);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.route_mouse(event, MouseKind::Drag);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            // Route the raw vertical delta through the controller's wheel-scroll
            // ladder (mouse reporting → alternate-scroll cursor keys → scrollback
            // viewport). `scrollingDeltaY` is positive-up (matching upstream's
            // "positive is up" convention; macOS natural-scrolling inversion is
            // already applied by AppKit). Precision (trackpad) deltas are pixels;
            // non-precision are wheel ticks — the ladder scales each accordingly.
            let dy = event.scrollingDeltaY();
            if dy == 0.0 {
                return;
            }
            let precision = event.hasPreciseScrollingDeltas();
            let mods = mods_from_flags(event.modifierFlags());
            let (tab, surface) = (self.ivars().tab, self.ivars().surface);
            self.with_controller(|c| {
                c.wheel_to_surface(tab, surface, dy, precision, mods)
            });
        }
    }

    unsafe impl NSTextInputClient for TerminalView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _replacement_range: NSRange) {
            let s = self
                .ivars()
                .surrogates
                .borrow_mut()
                .decode(&any_to_utf16(string));
            let sent = {
                let mut preedit = self.ivars().preedit.borrow_mut();
                // Commit: inside a keyDown it accumulates (drained in
                // finish_key_event); outside, send immediately.
                preedit.commit(&s).map(str::to_owned)
            };
            if let Some(text) = sent
                && !text.is_empty()
            {
                self.encode_key(&RawKeyEvent::committed_text(&text));
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &AnyObject,
            _selected_range: NSRange,
            _replacement_range: NSRange,
        ) {
            let s = any_to_string(string);
            self.ivars().preedit.borrow_mut().set_marked(&s);
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.ivars().preedit.borrow_mut().unmark();
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.ivars().preedit.borrow().is_composing()
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            // AppKit counts UTF-16 units.
            let preedit = self.ivars().preedit.borrow();
            NSRange::new(0, preedit.marked_text().encode_utf16().count())
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            // NSTextInputClient's marked-text selection, not the terminal's
            // mouse selection (that's engine-side; see crate::selection /
            // crate::app::Controller::mouse_to_tab). This app never has a
            // selected range within IME marked text, so always report empty, at
            // the start as upstream does.
            NSRange::new(0, 0)
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            _range: NSRange,
            _actual_range: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, range: NSRange, _actual_range: NSRangePointer) -> NSRect {
            // The view is flipped, so its origin is the top left, like that of the grid.
            let rect = self
                .ivars()
                .cursor_place
                .get()
                .map(|place| {
                    let width = self.preedit().map_or(0, |p| p.width());
                    let rect = place.text_rect(width, range.location, range.length);
                    NSRect::new(
                        NSPoint::new(rect.x, rect.y),
                        NSSize::new(rect.width, rect.height),
                    )
                })
                .unwrap_or_default();
            let rect = self.convertRect_toView(rect, None);
            match self.window() {
                Some(window) => window.convertRectToScreen(rect),
                None => rect,
            }
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
            0
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, _selector: Sel) {
            // Suppress the default NSBeep for unhandled selectors.
        }
    }
);

impl TerminalView {
    /// Allocate the view for `tab`, wired to `controller`, hosting a fresh
    /// [`HostLayer`](qwertty_term_renderer::metal::IOSurfaceLayer).
    ///
    /// # Safety
    /// `controller` must outlive the view (the app owns both for the process
    /// lifetime) and only be dereferenced on the main thread.
    pub fn new(
        mtm: objc2::MainThreadMarker,
        tab: TabId,
        surface: SurfaceId,
        controller: *const Controller,
    ) -> Retained<Self> {
        repeat_held_letters();
        let layer = qwertty_term_renderer::metal::IOSurfaceLayer::new();
        let this = Self::alloc(mtm).set_ivars(Ivars {
            preedit: RefCell::new(Preedit::new()),
            cursor_place: Cell::new(None),
            surrogates: RefCell::default(),
            pressed: RefCell::default(),
            tab,
            surface,
            controller,
            layer,
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        // Host the render layer: layer-backed view whose layer is our IOSurface
        // layer.
        this.setWantsLayer(true);
        let calayer: &CALayer = this.ivars().layer.as_layer();
        this.setLayer(Some(calayer));

        // Tells the view where the mouse is, also in a window that isn't the key window, as
        // upstream does. `InVisibleRect` follows the view's bounds, so no `updateTrackingAreas`
        // bookkeeping.
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                mtm.alloc(),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                options,
                Some(&this),
                None,
            )
        };
        this.addTrackingArea(&tracking);
        this
    }

    /// The tab this view belongs to.
    pub fn tab(&self) -> TabId {
        self.ivars().tab
    }

    /// The surface (pane) this view is.
    pub fn surface(&self) -> SurfaceId {
        self.ivars().surface
    }

    /// The text that the input method is composing, to draw at the cursor.
    pub fn preedit(&self) -> Option<qwertty_term_renderer::snapshot::Preedit> {
        let preedit = self.ivars().preedit.borrow();
        qwertty_term_renderer::snapshot::Preedit::new(preedit.marked_text())
    }

    /// Tell the view where the cursor is, for the window of the input method.
    pub fn set_cursor_place(&self, place: CursorPlace) {
        self.ivars().cursor_place.set(Some(place));
    }

    /// The host layer to present into.
    pub fn host_layer(&self) -> &qwertty_term_renderer::metal::IOSurfaceLayer {
        &self.ivars().layer
    }

    /// Pin the presented surface flush to the *visual top* of the view.
    ///
    /// The surface is sized to a whole number of cells, so it is up to one cell
    /// shorter than the view; the leftover strip is uncovered layer area. The
    /// renderer's layer defaults to `kCAGravityTopLeft`, but this view returns
    /// `isFlipped == true`, which makes AppKit set the backing layer's
    /// `geometryFlipped = true` — inverting the layer's Y axis. In that flipped
    /// geometry, `kCAGravityTopLeft` pins contents to the layer's max-Y corner,
    /// which is the *visual bottom*, so the uncovered strip lands at the *top* —
    /// exactly the reported dark band directly under the titlebar.
    ///
    /// Setting `kCAGravityBottomLeft` here pins contents to the layer's min-Y
    /// corner in flipped geometry = the *visual top*, so the surface sits flush
    /// under the titlebar (matching real Ghostty) and the sub-cell remainder
    /// moves to the bottom edge — where a terminal's partial last row belongs,
    /// and where the window's terminal-coloured background makes it invisible.
    ///
    /// Called once at view attachment; must run on the main thread.
    pub fn pin_surface_to_top(&self) {
        // SAFETY: `kCAGravityBottomLeft` is a valid contents-gravity constant;
        // main-thread call at attachment time.
        unsafe {
            self.ivars()
                .layer
                .as_layer()
                .setContentsGravity(kCAGravityBottomLeft);
        }
    }

    /// Whether the host layer's `contentsGravity` is the visual-top-pinning value
    /// installed by [`Self::pin_surface_to_top`] (smoke/test only).
    pub fn surface_pinned_to_top(&self) -> bool {
        let gravity = self.ivars().layer.as_layer().contentsGravity();
        // SAFETY: `kCAGravityBottomLeft` is a valid framework NSString constant.
        let want: &NSString = unsafe { kCAGravityBottomLeft };
        gravity.to_string() == want.to_string()
    }

    /// If `event` is one of the built-in tab-navigation chords, run its action
    /// against the controller and return `true` (consuming the event so it never
    /// reaches the PTY encoder). Otherwise return `false` so AppKit keeps
    /// dispatching (→ `keyDown:` → encoder). Called from `performKeyEquivalent:`.
    ///
    /// Feed the event to the leader-key sequence state machine (see
    /// [`crate::app::Controller::handle_key_sequence`]). Returns `true` if it was
    /// consumed (started/continued/completed/aborted a sequence).
    fn try_handle_keybind_sequence(&self, event: &NSEvent) -> bool {
        let chord = chord_from_nsevent(event);
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        self.with_controller(|c| c.handle_key_sequence(tab, surface, chord))
            .unwrap_or(false)
    }

    fn try_handle_keybind_chord(&self, event: &NSEvent) -> bool {
        let chord = chord_from_nsevent(event);
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        // One lookup against the unified keybind `Set` (default keymap + user
        // config), replacing the former separate search / split / tab tables. The
        // `Set` holds at most one binding per trigger, so there's no cross-table
        // precedence to preserve. A resolved tab/split/search chord is consumed;
        // anything else (menu / byte actions) returns false and falls through to
        // `keyDown:`. `end_search` self-gates on an open search bar so a plain
        // Escape still reaches the PTY encoder.
        self.with_controller(|c| c.handle_keybind_chord(tab, surface, chord))
            .unwrap_or(false)
    }

    /// The window's first responder if it is a text field editor (an `NSText`),
    /// i.e. the search box is currently being edited. `None` when this terminal
    /// view (or anything that isn't an editable field) holds focus. AppKit's
    /// field editor is the actual first responder while an `NSTextField` is being
    /// edited, so this is the precise "is the user typing in the search box"
    /// signal — the only editable text field in the app is the search needle.
    fn focused_field_editor(&self) -> Option<Retained<AnyObject>> {
        let window = self.window()?;
        // SAFETY: main-thread AppKit accessors. `firstResponder` returns a +0
        // (autoreleased) responder or nil; we retain it before use. `NSText` is
        // the field-editor superclass (the concrete editor is an `NSTextView`).
        unsafe {
            let responder: *mut AnyObject = msg_send![&*window, firstResponder];
            if responder.is_null() {
                return None;
            }
            let is_text: bool = msg_send![responder, isKindOfClass: objc2::class!(NSText)];
            if is_text {
                Retained::retain(responder)
            } else {
                None
            }
        }
    }

    /// Handle a `performKeyEquivalent:` while the search field's editor (`editor`)
    /// is first responder. Returns `true` when the event was consumed.
    ///
    /// The search box is a plain `NSTextField`, so its field editor already does
    /// all native editing — caret movement, word/line motion, selection, and the
    /// user's own system-configured Ctrl-emacs key bindings — *as long as we
    /// don't intercept the keys first*. So this only handles two things and lets
    /// everything else fall through to the field editor untouched:
    ///
    /// 1. The standard Command editing chords (Cmd+A/C/X/V/Z), which the app
    ///    would otherwise route to the terminal (Cmd+C would copy the terminal
    ///    selection; Cmd+V would paste into the shell). They are forwarded to the
    ///    field editor via the standard AppKit selectors so the search box
    ///    copies/pastes/selects its own text.
    /// 2. The search-navigation chords (Cmd+G / Cmd+Shift+G to move, Cmd+Shift+F /
    ///    Escape to close), which still resolve through the keybind path so
    ///    next/previous/close work while the field has focus. Only *search*
    ///    chords are consumed here — clipboard/tab/split/font chords and leaders
    ///    are deliberately not, so a bound `ctrl+a` leader can't steal the emacs
    ///    "start of line" the field editor gives it.
    fn perform_field_editor_key_equivalent(&self, event: &NSEvent, editor: &AnyObject) -> bool {
        // 1. Standard editing chords → the field editor.
        if let Some(selector) = standard_edit_selector(event) {
            // SAFETY: `editor` is the field editor (checked by the caller). Guard
            // with `respondsToSelector:` so a chord it can't service (e.g. undo:
            // with no undo manager) falls through instead of raising an
            // unrecognized-selector exception. `sender` is nil, as AppKit passes
            // for menu-driven edits.
            let handled = unsafe {
                let responds: bool = msg_send![editor, respondsToSelector: selector];
                if responds {
                    let sender: *mut AnyObject = core::ptr::null_mut();
                    let _: *mut AnyObject =
                        msg_send![editor, performSelector: selector, withObject: sender];
                }
                responds
            };
            if handled {
                return true;
            }
        }

        // 2. Search-navigation chords still fire while typing.
        let chord = chord_from_nsevent(event);
        let tab = self.ivars().tab;
        if self
            .with_controller(|c| c.handle_search_field_chord(tab, chord))
            .unwrap_or(false)
        {
            return true;
        }

        // 3. Everything else — typing, caret/word/line motion, selection, and the
        //    user's system Ctrl-emacs bindings — reaches the field editor
        //    untouched.
        false
    }

    /// If `event` matches a user `text:` keybind, send its bytes to this
    /// surface's pty (via the controller) and return `true` (consuming it before
    /// the encoder). Otherwise `false`. Called at the top of `keyDown:`.
    fn try_handle_text_keybind(&self, event: &NSEvent) -> bool {
        let chord = chord_from_nsevent(event);
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        self.with_controller(|c| c.try_text_keybind_to_surface(tab, surface, chord))
            .unwrap_or(false)
    }

    /// Encodes a key event for this surface and sends the result to its program. The controller has
    /// the terminal modes that decide the encoding.
    fn encode_key(&self, raw: &RawKeyEvent) {
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        self.with_controller(|c| c.encode_key_to_surface(tab, surface, raw));
    }

    /// Whether key events are for this view, and not for its search field or another pane.
    fn is_first_responder(&self) -> bool {
        let responder = self.window().and_then(|window| window.firstResponder());
        responder.is_some_and(|responder| std::ptr::eq(&**responder, &****self))
    }

    /// Whether a click goes to the program, and not to the app.
    fn is_for_program(&self, event: &NSEvent) -> bool {
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        let mods = mods_from_flags(event.modifierFlags());
        self.with_controller(|c| c.surface_reporting_active(tab, surface, mods))
            .unwrap_or(false)
    }

    /// Convert a mouse `NSEvent` to top-left device-pixel coordinates and route
    /// it through the controller (which drops it unless the program enabled
    /// mouse reporting). The view is flipped, so `locationInWindow` converted to
    /// view space already has a top-left origin; scale to device pixels.
    fn route_mouse(&self, event: &NSEvent, kind: MouseKind) {
        use qwertty_term_input::mouse::Action;

        let win_pt = event.locationInWindow();
        let view_pt = self.convertPoint_fromView(win_pt, None);
        let scale = self.window().map(|w| w.backingScaleFactor()).unwrap_or(2.0);
        let x = (view_pt.x * scale) as f32;
        let y = (view_pt.y * scale) as f32;

        let mods = mods_from_flags(event.modifierFlags());
        let button = button_from_appkit(event.buttonNumber());
        let (action, button) = match kind {
            MouseKind::Down => (Action::Press, Some(button)),
            MouseKind::Up => (Action::Release, Some(button)),
            MouseKind::Drag => (Action::Motion, Some(button)),
            MouseKind::Move => (Action::Motion, None),
        };
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        self.with_controller(|c| c.mouse_to_surface(tab, surface, action, button, mods, x, y));
    }

    /// Run `f` with the controller, if the back-pointer is set.
    fn with_controller<R>(&self, f: impl FnOnce(&Controller) -> R) -> Option<R> {
        let ptr = self.ivars().controller;
        if ptr.is_null() {
            return None;
        }
        // SAFETY: main-thread-only; the controller outlives the view.
        Some(f(unsafe { &*ptr }))
    }

    /// If `mouse-hide-while-typing` is on, hide the cursor until the mouse next
    /// moves (upstream `mouse-hide-while-typing`; AppKit's
    /// `setHiddenUntilMouseMoves(true)` is exactly this behavior — it
    /// auto-reveals on the next move, so no manual show path is needed).
    fn maybe_hide_cursor_while_typing(&self) {
        if self.with_controller(|c| c.mouse_hide_while_typing()) == Some(true) {
            NSCursor::setHiddenUntilMouseMoves(true);
        }
    }

    /// Build the right-click context menu for this pane from the pure
    /// [`context_items`](crate::context_menu::context_items) model. Each
    /// actionable item targets this view's `ghosttyContextMenuAction:` selector
    /// and carries the action's tag; separators are inserted verbatim.
    fn build_context_menu(&self, has_selection: bool) -> Retained<NSMenu> {
        let mtm = self.mtm();
        let (tab, surface) = (self.ivars().tab, self.ivars().surface);
        let state = self.with_controller(|c| c.pane_menu_state(tab, surface));
        let state = state.flatten();
        let is_enabled = |action: crate::context_menu::ContextAction| {
            state.is_some_and(|state| state.is_enabled(&action.action()))
        };
        let menu = NSMenu::new(mtm);
        // Items are gray because of the pane they act on, which need not have the focus.
        menu.setAutoenablesItems(false);
        let empty = NSString::from_str("");
        for item in crate::context_menu::context_items(has_selection) {
            match item {
                crate::context_menu::ContextItem::Separator => {
                    menu.addItem(&NSMenuItem::separatorItem(mtm));
                }
                crate::context_menu::ContextItem::Action(action) => {
                    let title = NSString::from_str(action.title());
                    // SAFETY: standard NSMenuItem construction on the main
                    // thread; the selector is implemented on this class.
                    let menu_item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            mtm.alloc(),
                            &title,
                            Some(sel!(ghosttyContextMenuAction:)),
                            &empty,
                        )
                    };
                    menu_item.setTag(action.tag());
                    menu_item.setEnabled(is_enabled(action));
                    let command = crate::menu::Command::Action(action.action());
                    crate::app::show_symbol(&menu_item, crate::menu::symbol(&command));
                    // SAFETY: the target (this view) outlives the transient
                    // context menu; main-thread call.
                    unsafe { menu_item.setTarget(Some(self)) };
                    menu.addItem(&menu_item);
                }
            }
        }
        menu
    }
}

/// Which AppKit method an event came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Down,
    Up,
    /// `flagsChanged:`. AppKit raises an exception for the characters of these events.
    Modifier,
}

/// Extract a [`RawKeyEvent`] from a real `NSEvent`. Mirrors the field reads in
/// upstream `NSEvent+Extension.swift::ghosttyKeyEvent` + `ghosttyCharacters`,
/// including the raw `NX_DEVICER*` right-side modifier bits.
fn raw_from_nsevent(event: &NSEvent, kind: KeyKind) -> RawKeyEvent {
    let keycode: u16 = event.keyCode();
    let is_up = kind == KeyKind::Up;
    let is_repeat = kind == KeyKind::Down && event.isARepeat();
    let flags: NSEventModifierFlags = event.modifierFlags();
    let raw_flags = flags.0 as u64;

    let text = match kind {
        KeyKind::Down => text_from_nsevent(event),
        KeyKind::Up | KeyKind::Modifier => String::new(),
    };
    let unshifted_codepoint = if kind == KeyKind::Modifier {
        0
    } else {
        let characters = characters_with(event, NSEventModifierFlags::empty());
        characters.chars().next().map_or(0, u32::from)
    };

    RawKeyEvent {
        keycode,
        is_repeat,
        is_up,
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
        command: flags.contains(NSEventModifierFlags::Command),
        caps_lock: flags.contains(NSEventModifierFlags::CapsLock),
        // Right-side device bits from the raw modifier mask (upstream
        // `ghosttyMods` reads these NX_DEVICER*KEYMASK bits directly).
        shift_right: raw_flags & NX_DEVICERSHIFTKEYMASK != 0,
        ctrl_right: raw_flags & NX_DEVICERCTLKEYMASK != 0,
        option_right: raw_flags & NX_DEVICERALTKEYMASK != 0,
        command_right: raw_flags & NX_DEVICERCMDKEYMASK != 0,
        text,
        unshifted_codepoint,
    }
}

/// The characters of `event`'s key with other modifiers.
fn characters_with(event: &NSEvent, flags: NSEventModifierFlags) -> String {
    event
        .charactersByApplyingModifiers(flags)
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// The character that the keyboard layout has on `key`, if it's one that types something.
pub(crate) fn character_of_key(key: qwertty_term_input::key::Key) -> Option<char> {
    key.codepoint()?;
    let entry = qwertty_term_input::keymap::ENTRIES
        .iter()
        .find(|entry| entry.key == key)?;
    let empty = NSString::new();
    // SAFETY: the arguments have the types that this method declares, and a context may be nil.
    let event: Option<Retained<NSEvent>> = unsafe {
        msg_send![
            objc2::class!(NSEvent),
            keyEventWithType: objc2_app_kit::NSEventType::KeyDown,
            location: NSPoint::new(0.0, 0.0),
            modifierFlags: NSEventModifierFlags::empty(),
            timestamp: 0.0_f64,
            windowNumber: 0_isize,
            context: std::ptr::null::<AnyObject>(),
            characters: &*empty,
            charactersIgnoringModifiers: &*empty,
            isARepeat: false,
            keyCode: entry.native,
        ]
    };
    let characters = characters_with(&*event?, NSEventModifierFlags::empty());
    let is_visible = |c: &char| !c.is_control() && !c.is_whitespace();
    characters.chars().next().filter(is_visible)
}

/// The text of a keyDown, if the input method doesn't use it.
fn text_from_nsevent(event: &NSEvent) -> String {
    let flags = event.modifierFlags();
    event.characters().map_or_else(String::new, |characters| {
        text_of_characters(
            &characters.to_string(),
            flags.contains(NSEventModifierFlags::Option),
            || characters_with(event, flags - NSEventModifierFlags::Control),
        )
    })
}

/// The same keyDown as if Option weren't held. Port of the `translationEvent` of upstream's
/// `keyDown`.
fn event_without_option(event: &NSEvent) -> Option<Retained<NSEvent>> {
    let flags = event.modifierFlags() - NSEventModifierFlags::Option;
    let characters = NSString::from_str(&characters_with(event, flags));
    let ignoring = event.charactersIgnoringModifiers().unwrap_or_default();
    // SAFETY: the arguments have the types that this method declares, and its context is unused.
    unsafe {
        msg_send![
            objc2::class!(NSEvent),
            keyEventWithType: event.r#type(),
            location: event.locationInWindow(),
            modifierFlags: flags,
            timestamp: event.timestamp(),
            windowNumber: event.windowNumber(),
            context: std::ptr::null::<AnyObject>(),
            characters: &*characters,
            charactersIgnoringModifiers: &*ignoring,
            isARepeat: event.isARepeat(),
            keyCode: event.keyCode(),
        ]
    }
}

// The right-side device modifier masks (`<IOKit/hidsystem/IOLLEvent.h>`),
// carried in the low bits of `NSEvent.modifierFlags`. objc2's safe surface
// doesn't name them, so we test the raw bits like upstream `ghosttyMods`.
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;

/// Which kind of pointer transition a mouse handler represents.
#[derive(Clone, Copy)]
enum MouseKind {
    Down,
    Up,
    Drag,
    /// A movement without a button.
    Move,
}

/// Build `qwertty_term_input` [`Mods`](qwertty_term_input::key_mods::Mods) from
/// NSEvent modifier flags (shift/ctrl/alt/super only — what mouse encoding
/// uses).
fn mods_from_flags(flags: NSEventModifierFlags) -> qwertty_term_input::key_mods::Mods {
    qwertty_term_input::key_mods::Mods {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        super_: flags.contains(NSEventModifierFlags::Command),
        ..Default::default()
    }
}

/// A key press as shortcuts see it.
pub(crate) fn chord_from_nsevent(event: &NSEvent) -> Chord {
    let first = |text: String| text.chars().next();
    Chord {
        key: key_from_macos_keycode(event.keyCode()),
        mods: tab_mods_from_flags(event.modifierFlags()),
        typed: event.characters().and_then(|text| first(text.to_string())),
        unshifted: first(characters_with(event, NSEventModifierFlags::empty())),
    }
}

/// Build the tab-keybind [`TabMods`] from NSEvent modifier flags. Distinct from
/// [`mods_from_flags`] (which yields the encoder's `qwertty_term_input` mods): this is
/// the four-modifier bitset the built-in tab table matches on.
fn tab_mods_from_flags(flags: NSEventModifierFlags) -> TabMods {
    TabMods {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        super_: flags.contains(NSEventModifierFlags::Command),
    }
}

/// Map a key-equivalent event to the standard AppKit text-editing selector it
/// should drive in a text field: Cmd+A → `selectAll:`, Cmd+C → `copy:`, Cmd+X →
/// `cut:`, Cmd+V → `paste:`, Cmd+Z → `undo:`, Cmd+Shift+Z → `redo:`. `None` for
/// anything else (so the caller lets it fall through). Matches on
/// `charactersIgnoringModifiers` — the character the key produces in the current
/// layout, ignoring Cmd/Shift — exactly as `NSMenu` matches its key equivalents,
/// so these work on non-US layouts. Any Ctrl/Option modifier disqualifies the
/// event (those belong to the field editor's own key bindings).
fn standard_edit_selector(event: &NSEvent) -> Option<Sel> {
    let flags = event.modifierFlags();
    if !flags.contains(NSEventModifierFlags::Command)
        || flags.contains(NSEventModifierFlags::Control)
        || flags.contains(NSEventModifierFlags::Option)
    {
        return None;
    }
    let shift = flags.contains(NSEventModifierFlags::Shift);
    let ch = event
        .charactersIgnoringModifiers()
        .and_then(|s| s.to_string().chars().next())
        .map(|c| c.to_ascii_lowercase());
    match (ch, shift) {
        (Some('a'), false) => Some(sel!(selectAll:)),
        (Some('c'), false) => Some(sel!(copy:)),
        (Some('x'), false) => Some(sel!(cut:)),
        (Some('v'), false) => Some(sel!(paste:)),
        (Some('z'), false) => Some(sel!(undo:)),
        (Some('z'), true) => Some(sel!(redo:)),
        _ => None,
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyInputSourceID: *const CFString;
    fn TISCopyCurrentKeyboardInputSource() -> *mut CFType;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut CFType;
    fn TISGetInputSourceProperty(source: *const CFType, key: *const CFString) -> *const CFString;
}

/// The ID of the current input method, or of the keyboard layout if there is none. Port of
/// `KeyboardLayout.id`.
fn input_source_id() -> Option<String> {
    // SAFETY: views live on the main thread, as this function requires. It returns an object that
    // the caller owns.
    unsafe { id_of_input_source(TISCopyCurrentKeyboardInputSource()) }
}

/// The ID of the current keyboard layout, also while an input method uses it. Port of
/// `KeymapDarwin.sourceId`.
pub(crate) fn keyboard_layout_id() -> Option<String> {
    // SAFETY: as above. The controller lives on the main thread too.
    unsafe { id_of_input_source(TISCopyCurrentKeyboardLayoutInputSource()) }
}

/// # Safety
///
/// Only on the main thread, with an input source that this may release, or null.
unsafe fn id_of_input_source(source: *mut CFType) -> Option<String> {
    // SAFETY: the caller guarantees the first. The value of this property is a string that lives
    // as long as the source.
    unsafe {
        let source = CFRetained::from_raw(NonNull::new(source)?);
        let id = TISGetInputSourceProperty(&*source, kTISPropertyInputSourceID);
        id.as_ref().map(|id| id.to_string())
    }
}

/// Makes a held letter repeat. AppKit would show a menu of accents instead (upstream sets the same
/// default in `AppDelegate`). Someone who set it themselves keeps their choice.
fn repeat_held_letters() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let key = NSString::from_str("ApplePressAndHoldEnabled");
        let off = NSNumber::new_bool(false);
        let defaults = NSDictionary::<NSString, AnyObject>::from_slices(&[&*key], &[&**off]);
        // SAFETY: the dictionary has a string key and a property list value.
        unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
    });
}

/// Extract a Rust `String` from an NSString/NSAttributedString `id`.
fn any_to_string(obj: &AnyObject) -> String {
    // SAFETY: `obj` is the `id` AppKit passed to insertText/setMarkedText; it's
    // always an NSString or NSAttributedString.
    unsafe {
        let is_attr: bool = {
            let cls = objc2::class!(NSAttributedString);
            msg_send![obj, isKindOfClass: cls]
        };
        if is_attr {
            let s: Retained<NSString> = msg_send![obj, string];
            s.to_string()
        } else {
            let s: &NSString = &*(obj as *const AnyObject as *const NSString);
            s.to_string()
        }
    }
}

/// The UTF-16 text of an NSString/NSAttributedString `id`, which can be half of a character.
fn any_to_utf16(obj: &AnyObject) -> Vec<u16> {
    // SAFETY: `obj` is the `id` AppKit passed to insertText; it's always an NSString or
    // NSAttributedString. The loop stays within the length of the string.
    unsafe {
        let is_attr: bool = msg_send![obj, isKindOfClass: objc2::class!(NSAttributedString)];
        let attributed: Option<Retained<NSString>> = is_attr.then(|| msg_send![obj, string]);
        let s: &NSString = match &attributed {
            Some(s) => s,
            None => &*(obj as *const AnyObject as *const NSString),
        };
        (0..s.length()).map(|i| s.characterAtIndex(i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_half_of_a_character_from_a_string() {
        let half = 0xD83D_u16;
        // SAFETY: the pointer and the length describe `half`.
        let s: Retained<NSString> = unsafe {
            msg_send![
                <NSString as objc2::ClassType>::class(),
                stringWithCharacters: &half as *const u16,
                length: 1usize,
            ]
        };
        assert_eq!(any_to_utf16(&s), [half]);
        let s = NSString::from_str("a\u{1F600}");
        assert_eq!(any_to_utf16(&s), [0x61, 0xD83D, 0xDE00]);
        let s = NSAttributedString::from_nsstring(&s);
        assert_eq!(any_to_utf16(&s), [0x61, 0xD83D, 0xDE00]);
    }
}
