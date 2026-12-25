//! The flat tab strip that takes the place of the title bar and the tab bar of macOS (ADR 008).
//!
//! Each tab still has a window of its own, and macOS groups them. The strip only replaces what
//! macOS draws, so every window has one, and all strips of a group show the same tabs. What a strip
//! shows and where is in [`crate::tab_strip`].

use std::cell::OnceCell;

use objc2::Message;
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityRadioButtonRole, NSAccessibilityTabButtonSubrole,
    NSAccessibilityTabGroupRole, NSAutoresizingMaskOptions, NSBezierPath, NSButton, NSEvent,
    NSFont, NSFontWeightRegular, NSImage, NSImageSymbolConfiguration, NSLayoutAttribute,
    NSLineBreakMode, NSTextField, NSTitlebarAccessoryViewController, NSTitlebarSeparatorStyle,
    NSTrackingArea, NSTrackingAreaOptions, NSWindowButton, NSWindowOrderingMode,
    NSWindowTitleVisibility,
};
use objc2_foundation::{NSArray, NSNumber, NSUserDefaults};

use super::windows::align_tabs;
use super::*;
use crate::progress::ProgressCategory;
use crate::tab_strip::{
    BELL, Rgb, Strip, StripColors, StripTab, TabMenuAction, clamp_scroll, drop_index,
    scroll_to_show, tab_menu, tab_widths,
};

/// Space on both sides of a title.
const PADDING: f64 = 10.0;
const DOT: f64 = 6.0;
const LINE: f64 = 2.0;
const BUTTON: f64 = 30.0;
/// The button that lists all tabs, with their number.
const LIST_BUTTON: f64 = 46.0;
const CLOSE_BUTTON: f64 = 22.0;
const CLOSE_SYMBOL: f64 = 9.0;
/// How far the mouse moves before a click becomes a drag.
const DRAG_START: f64 = 4.0;
/// How far above or below the strip a dragged tab leaves it.
const TEAR_OFF: f64 = 24.0;

fn color((r, g, b): Rgb) -> Retained<NSColor> {
    let channel = |c: u8| f64::from(c) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(r), channel(g), channel(b), 1.0)
}

fn fill(rect: NSRect, with: Rgb) {
    color(with).set();
    NSBezierPath::bezierPathWithRect(rect).fill();
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

define_class!(
    // SAFETY: NSWindow has no rules that this breaks, and there is no Drop.
    #[unsafe(super(NSWindow))]
    #[name = "QwerttyTermTabStripWindow"]
    #[thread_kind = MainThreadOnly]
    /// A window without the tab bar of macOS.
    pub(super) struct TabStripWindow;

    impl TabStripWindow {
        /// macOS adds its tab bar here, below the title bar. The app adds nothing itself.
        #[unsafe(method(addTitlebarAccessoryViewController:))]
        fn add_accessory(&self, accessory: &NSTitlebarAccessoryViewController) {
            // SAFETY: the method of the superclass, with its own argument.
            unsafe {
                let _: () = msg_send![super(self), addTitlebarAccessoryViewController: accessory];
            }
            if accessory.layoutAttribute() == NSLayoutAttribute::Bottom {
                accessory.setHidden(true);
            }
        }
    }
);

impl TabStripWindow {
    pub(super) fn open(
        mtm: MainThreadMarker,
        content: NSRect,
        style: NSWindowStyleMask,
    ) -> Retained<NSWindow> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: the designated initializer of NSWindow.
        let this: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: content,
                styleMask: style | NSWindowStyleMask::FullSizeContentView,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        this.setTitlebarAppearsTransparent(true);
        this.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        this.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
        this.into_super()
    }
}

/// A tab on its way to another place.
#[derive(Clone, Copy)]
struct Drag {
    index: usize,
    /// The left edge, among the tabs.
    left: f64,
    /// Far enough from the strip to leave it.
    outside: bool,
}

pub struct TabStripIvars {
    controller: Controller,
    /// The tab of the window that this strip is in.
    tab: TabId,
    shown: RefCell<Option<Strip>>,
    /// Cuts off the tabs that don't fit.
    clip: Retained<NSView>,
    items: RefCell<Vec<Retained<TabItem>>>,
    widths: RefCell<Vec<f64>>,
    new_tab: Retained<NSButton>,
    list: Retained<NSButton>,
    /// Where the tabs start, right of the window buttons.
    inset: Cell<f64>,
    scroll: Cell<f64>,
    drag: Cell<Option<Drag>>,
}

define_class!(
    // SAFETY: NSView has no rules that this breaks, and there is no Drop.
    #[unsafe(super(NSView))]
    #[name = "QwerttyTermTabStrip"]
    #[ivars = TabStripIvars]
    #[thread_kind = MainThreadOnly]
    pub struct TabStrip;

    impl TabStrip {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the method of the superclass, with its own argument.
            unsafe {
                let _: () = msg_send![super(self), setFrameSize: size];
            }
            self.lay_out(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            if let Some(colors) = self.colors() {
                fill(self.bounds(), colors.bar);
            }
        }

        // The strip moves the window itself, so that its tabs can be dragged.
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.press_title_bar(event);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (x, y) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            // A mouse wheel only goes up and down.
            let by = if x.abs() > y.abs() { x } else { y };
            let by = if event.hasPreciseScrollingDeltas() { by } else { by * 20.0 };
            let ivars = self.ivars();
            ivars.scroll.set(ivars.scroll.get() - by);
            self.lay_out(false);
        }

        #[unsafe(method(qwerttyStripNewTab:))]
        fn new_tab(&self, _sender: Option<&AnyObject>) {
            self.ivars().controller.new_tab_in(self.ivars().tab);
        }

        #[unsafe(method(qwerttyStripList:))]
        fn list(&self, _sender: Option<&AnyObject>) {
            let menu = self.list_menu();
            let button = &self.ivars().list;
            let below = NSPoint::new(button.frame().origin.x, self.bounds().size.height);
            menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(self));
        }

        #[unsafe(method(qwerttyStripSelect:))]
        fn select(&self, item: &NSMenuItem) {
            self.ivars().controller.show_tab(TabId(item.tag() as u64));
        }
    }
);

impl TabStrip {
    /// Put a strip above `container`, which becomes smaller, and make both the contents of
    /// `window`. The window grows by the height of the strip.
    pub(super) fn install(
        window: &NSWindow,
        container: &NSView,
        controller: Controller,
        tab: TabId,
        background: Rgb,
    ) -> Retained<Self> {
        let mtm = MainThreadMarker::from(window);
        // As high as the title bar, so that the window buttons are in the middle.
        let height = window.frame().size.height - window.contentLayoutRect().size.height;
        let size = container.frame().size;
        window.setContentSize(NSSize::new(size.width, size.height + height));

        let clip = NSView::new(mtm);
        clip.setWantsLayer(true);
        if let Some(layer) = clip.layer() {
            layer.setMasksToBounds(true);
        }
        let new_tab = button(mtm, "plus", "New Tab", sel!(qwerttyStripNewTab:));
        let list = button(mtm, "chevron.down", "All Tabs", sel!(qwerttyStripList:));
        list.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        list.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageLeft);
        list.setImageHugsTitle(true);
        list.setHidden(true);

        let this = Self::alloc(mtm).set_ivars(TabStripIvars {
            controller,
            tab,
            shown: RefCell::new(None),
            clip: clip.clone(),
            items: RefCell::new(Vec::new()),
            widths: RefCell::new(Vec::new()),
            new_tab: new_tab.clone(),
            list: list.clone(),
            inset: Cell::new(0.0),
            scroll: Cell::new(0.0),
            drag: Cell::new(None),
        });
        // SAFETY: the designated initializer of NSView.
        let this: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: rect(0.0, size.height, size.width, height)]
        };
        for button in [&new_tab, &list] {
            // SAFETY: the button doesn't keep its target alive, but is only used inside of it.
            unsafe { button.setTarget(Some(&this)) };
        }
        this.addSubview(&clip);
        this.addSubview(&new_tab);
        this.addSubview(&list);
        this.setAccessibilityElement(true);
        // SAFETY: reading a constant of the framework.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityTabGroupRole }));

        let host = NSView::initWithFrame(
            mtm.alloc(),
            rect(0.0, 0.0, size.width, size.height + height),
        );
        window.setContentView(Some(&host));
        container.setFrame(rect(0.0, 0.0, size.width, size.height));
        container.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        host.addSubview(container);
        host.addSubview(&this);
        this.show(Strip {
            tabs: vec![StripTab {
                id: tab,
                title: window.title().to_string(),
                bell: false,
                progress: None,
            }],
            selected: tab,
            subtitle: String::new(),
            active: true,
            background,
        });
        this
    }

    /// The height that the strip takes from the window.
    pub(super) fn height(&self) -> f64 {
        self.frame().size.height
    }

    fn colors(&self) -> Option<StripColors> {
        let shown = self.ivars().shown.borrow();
        shown
            .as_ref()
            .map(|strip| StripColors::new(strip.background, strip.active))
    }

    /// Show `strip`, if it isn't what is shown already.
    pub(super) fn show(&self, strip: Strip) {
        let ivars = self.ivars();
        // The tabs must not change under the mouse.
        if ivars.drag.get().is_some() {
            return;
        }
        let ids = |strip: &Strip| strip.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
        let moved = {
            let shown = ivars.shown.borrow();
            if shown.as_ref() == Some(&strip) {
                drop(shown);
                // Full screen has no window buttons.
                if self.wanted_inset() != ivars.inset.get() {
                    self.lay_out(true);
                }
                return;
            }
            shown.as_ref().map(ids) != Some(ids(&strip))
        };
        let colors = StripColors::new(strip.background, strip.active);
        let was_hovered = {
            // A view stays with its tab, because what the mouse has begun with one, such as a click
            // or a menu, must not end with another. If the tab is gone, so is the view.
            let mut items = ivars.items.borrow_mut();
            let mut old = std::mem::take(&mut *items);
            let was_hovered = old.iter().any(|item| item.ivars().hovered.get());
            for tab in &strip.tabs {
                let known = old.iter().position(|item| item.ivars().tab == tab.id);
                items.push(match known {
                    Some(index) => old.swap_remove(index),
                    None => TabItem::new(self.mtm(), tab.id),
                });
            }
            was_hovered
        };
        if moved {
            self.stack_items();
        }
        for (item, tab) in self.items().iter().zip(&strip.tabs) {
            item.show(tab, &strip, colors);
        }
        let tint = color(colors.dim);
        ivars.new_tab.setContentTintColor(Some(&tint));
        ivars.list.setContentTintColor(Some(&tint));
        ivars
            .list
            .setTitle(&NSString::from_str(&strip.tabs.len().to_string()));
        *ivars.shown.borrow_mut() = Some(strip);
        self.setNeedsDisplay(true);
        self.lay_out(moved);
        if moved && was_hovered {
            // Another tab can be under the mouse now, without the mouse having moved.
            for item in self.items() {
                item.set_hovered(item.has_mouse());
            }
        }
    }

    /// Make the tabs the contents of the strip, in order, which is also that of VoiceOver.
    fn stack_items(&self) {
        let views: Vec<Retained<NSView>> = self
            .items()
            .into_iter()
            .map(|item| item.into_super().into_super().into_super())
            .collect();
        let views = NSArray::from_retained_slice(&views);
        self.ivars().clip.setSubviews(&views);
    }

    /// Where the tabs start.
    fn wanted_inset(&self) -> f64 {
        let zoom = self.window().and_then(|window| {
            let full_screen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
            window
                .standardWindowButton(NSWindowButton::ZoomButton)
                .filter(|button| !full_screen && !button.isHidden())
        });
        zoom.map_or(4.0, |button| {
            let frame = button.frame();
            frame.origin.x + frame.size.width + 8.0
        })
    }

    /// Place everything. With `follow`, scroll to the selected tab.
    fn lay_out(&self, follow: bool) {
        let ivars = self.ivars();
        let shown = ivars.shown.borrow();
        let Some(strip) = shown.as_ref() else { return };
        let items = ivars.items.borrow();
        let NSSize { width, height } = self.bounds().size;
        let inset = self.wanted_inset();
        ivars.inset.set(inset);

        let mut room = width - inset - BUTTON;
        let natural: Vec<f64> = items.iter().map(|item| item.natural_width()).collect();
        let mut widths = if strip.is_solo() {
            // A title can take all the room there is.
            vec![natural[0].min(room)]
        } else {
            tab_widths(&natural, room)
        };
        let crowded = widths.iter().sum::<f64>() > room + 0.5;
        if crowded {
            room -= LIST_BUTTON;
            widths = tab_widths(&natural, room);
        }
        let room = room.max(0.0);
        let selected = strip.tabs.iter().position(|tab| tab.id == strip.selected);
        let scroll = match selected {
            Some(selected) if follow => scroll_to_show(&widths, selected, ivars.scroll.get(), room),
            _ => clamp_scroll(&widths, ivars.scroll.get(), room),
        };
        ivars.scroll.set(scroll);

        let total: f64 = widths.iter().sum();
        let visible = total.min(room);
        ivars.clip.setFrame(rect(inset, 0.0, visible, height));
        ivars.list.setHidden(!crowded);
        ivars
            .list
            .setFrame(rect(inset + visible, 0.0, LIST_BUTTON, height));
        let end = inset + visible + if crowded { LIST_BUTTON } else { 0.0 };
        ivars.new_tab.setFrame(rect(end, 0.0, BUTTON, height));

        // The others make room where a dragged tab would land.
        let drag = ivars.drag.get();
        let gap = drag.map(|drag| (drag, drop_index(&widths, drag.index, drag.left)));
        let mut start = 0.0;
        let mut place = 0;
        for (index, (item, width)) in items.iter().zip(&widths).enumerate() {
            if let Some((drag, _)) = gap
                && drag.index == index
            {
                item.setFrame(rect(drag.left - scroll, 0.0, *width, height));
                item.setAlphaValue(if drag.outside { 0.4 } else { 1.0 });
                continue;
            }
            if let Some((drag, landing)) = gap
                && landing == place
            {
                start += widths[drag.index];
            }
            item.setFrame(rect(start - scroll, 0.0, *width, height));
            item.setAlphaValue(1.0);
            start += width;
            place += 1;
        }
        *ivars.widths.borrow_mut() = widths;
    }

    /// The left edge of a tab, among the tabs.
    fn left_of(&self, index: usize) -> f64 {
        self.ivars().widths.borrow().iter().take(index).sum()
    }

    fn drag(&self, drag: Drag) {
        let ivars = self.ivars();
        if ivars.drag.get().is_none() {
            // Above the others.
            let items = ivars.items.borrow();
            ivars.clip.addSubview(&items[drag.index]);
        }
        let end = {
            let widths = ivars.widths.borrow();
            widths.iter().sum::<f64>() - widths[drag.index]
        };
        // It stays among the others.
        let left = drag.left.clamp(0.0, end.max(0.0));
        ivars.drag.set(Some(Drag { left, ..drag }));
        self.lay_out(false);
    }

    /// Let go of the dragged tab, with the mouse at `mouse` on the screen.
    fn drop_tab(&self, mouse: NSPoint) {
        let ivars = self.ivars();
        let Some(drag) = ivars.drag.take() else {
            return;
        };
        let landing = drop_index(&ivars.widths.borrow(), drag.index, drag.left);
        if let Some(tab) = self.tab_at(drag.index) {
            if drag.outside {
                ivars.controller.tear_off_tab(tab, mouse);
            } else {
                ivars.controller.move_tab(tab, landing);
            }
            ivars.controller.refresh_tab_strips();
        }
        // After the new order is known, or the tab would jump back first.
        self.stack_items();
        self.lay_out(false);
    }

    fn tab_at(&self, index: usize) -> Option<TabId> {
        let shown = self.ivars().shown.borrow();
        Some(shown.as_ref()?.tabs.get(index)?.id)
    }

    fn is_solo(&self) -> bool {
        self.ivars()
            .shown
            .borrow()
            .as_ref()
            .is_some_and(Strip::is_solo)
    }

    /// Do what a title bar does: move the window, or zoom it on a double click.
    fn press_title_bar(&self, event: &NSEvent) {
        let Some(window) = self.window() else { return };
        if event.clickCount() != 2 {
            window.performWindowDragWithEvent(event);
            return;
        }
        // System Settings > Desktop & Dock.
        let action = NSUserDefaults::standardUserDefaults()
            .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
            .map(|action| action.to_string());
        match action.as_deref() {
            Some("None") => {}
            Some("Minimize") => window.performMiniaturize(None),
            _ => window.performZoom(None),
        }
    }

    fn list_menu(&self) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.mtm());
        let shown = self.ivars().shown.borrow();
        for tab in shown.iter().flat_map(|strip| &strip.tabs) {
            let item = self.menu_item(&tab.title, sel!(qwerttyStripSelect:), self);
            item.setTag(tab.id.0 as isize);
            if tab.id == self.ivars().tab {
                item.setState(objc2_app_kit::NSControlStateValueOn);
            }
            menu.addItem(&item);
        }
        menu
    }

    fn menu_item(&self, title: &str, action: Sel, target: &AnyObject) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(self.mtm());
        item.setTitle(&NSString::from_str(title));
        // SAFETY: `target` has the method, and lives as long as its strip.
        unsafe {
            item.setAction(Some(action));
            item.setTarget(Some(target));
        }
        item
    }

    /// Whether there is a button for the tabs that don't fit (smoke/test).
    pub(super) fn is_crowded(&self) -> bool {
        !self.ivars().list.isHidden()
    }

    /// Where the first tab is (smoke/test).
    pub(super) fn start(&self) -> f64 {
        self.ivars().clip.frame().origin.x
    }

    /// The part of the strip that shows tabs (smoke/test).
    pub(super) fn visible_width(&self) -> f64 {
        self.ivars().clip.frame().size.width
    }

    /// The tabs as the user sees them (smoke/test).
    pub(super) fn items(&self) -> Vec<Retained<TabItem>> {
        self.ivars().items.borrow().clone()
    }
}

/// A button without a border.
fn button(mtm: MainThreadMarker, symbol: &str, label: &str, action: Sel) -> Retained<NSButton> {
    let label = NSString::from_str(label);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        Some(&label),
    );
    // SAFETY: the target, set by the caller, has the method.
    let button = match image {
        Some(image) => unsafe {
            NSButton::buttonWithImage_target_action(&image, None, Some(action), mtm)
        },
        None => unsafe { NSButton::buttonWithTitle_target_action(&label, None, Some(action), mtm) },
    };
    button.setBordered(false);
    button.setToolTip(Some(&label));
    button.setAccessibilityLabel(Some(&label));
    button.setRefusesFirstResponder(true);
    button
}

pub struct TabItemIvars {
    /// The same for the life of the view.
    tab: TabId,
    label: Retained<NSTextField>,
    close: Retained<NSButton>,
    shown: RefCell<Option<(StripTab, StripColors, bool)>>,
    solo: Cell<bool>,
    hovered: Cell<bool>,
    /// Whether the mouse is on the close button.
    on_close: Cell<bool>,
    /// Tells of the mouse coming and going.
    area: OnceCell<Retained<NSTrackingArea>>,
    /// Where the mouse went down, in the window, and the left edge of the tab then.
    pressed: Cell<Option<(NSPoint, f64)>>,
}

define_class!(
    // SAFETY: NSButton has no rules that this breaks, and there is no Drop.
    #[unsafe(super(NSButton))]
    #[name = "QwerttyTermTabItem"]
    #[ivars = TabItemIvars]
    #[thread_kind = MainThreadOnly]
    /// One tab in a strip.
    ///
    /// It is a button, though it draws itself and handles the mouse, because a drag in a title bar
    /// moves the window otherwise. A plain view can't prevent that with `mouseDownCanMoveWindow`,
    /// and other controls only if they take the focus from the terminal.
    pub struct TabItem;

    impl TabItem {
        /// Draw with `drawRect:`, and not as a button does.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            false
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the method of the superclass, with its own argument.
            unsafe {
                let _: () = msg_send![super(self), setFrameSize: size];
            }
            self.lay_out();
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let shown = self.ivars().shown.borrow();
            let Some((tab, colors, selected)) = shown.as_ref() else { return };
            let NSSize { width, height } = self.bounds().size;
            // A dragged tab covers the others.
            fill(self.bounds(), colors.bar);
            if tab.bell {
                color(BELL).set();
                let dot = rect(PADDING, (height - DOT) / 2.0, DOT, DOT);
                NSBezierPath::bezierPathWithOvalInRect(dot).fill();
            }
            if *selected && !self.ivars().solo.get() {
                fill(rect(0.0, height - LINE, width, LINE), colors.accent);
            } else if let Some(progress) = tab.progress {
                let share = if progress.indeterminate { 1.0 } else { progress.fraction };
                let line = match progress.category {
                    ProgressCategory::Normal => colors.dim,
                    ProgressCategory::Error => (0xe5, 0x48, 0x4d),
                    ProgressCategory::Paused => BELL,
                };
                fill(rect(0.0, height - LINE, width * share, LINE), line);
            }
        }

        /// The title doesn't take clicks.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            // SAFETY: the method of the superclass, with its own argument.
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            let close: &NSView = &self.ivars().close;
            hit.map(|view| {
                if *view == *close {
                    view
                } else {
                    self.retain().into_super().into_super().into_super()
                }
            })
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: the method of the superclass.
            unsafe {
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
            // The tooltip has an area of its own.
            if self.ivars().area.get().is_some() {
                return;
            }
            // SAFETY: the owner has the methods for the mouse, and lives as long as the area.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    NSTrackingAreaOptions::MouseEnteredAndExited
                        | NSTrackingAreaOptions::MouseMoved
                        | NSTrackingAreaOptions::ActiveInActiveApp
                        | NSTrackingAreaOptions::InVisibleRect,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            let _ = self.ivars().area.set(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.set_hovered(true);
            self.point_at_close_button(event.locationInWindow());
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.point_at_close_button(event.locationInWindow());
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        // Selecting a tab brings its window to the front, with a strip of its own. The mouse stays
        // with this one, so it selects only when the button comes up and there is no drag.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let Some(strip) = self.strip() else { return };
            if strip.is_solo() {
                strip.press_title_bar(event);
                return;
            }
            let Some(index) = self.index() else { return };
            let left = strip.left_of(index);
            self.ivars().pressed.set(Some((event.locationInWindow(), left)));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let (Some(strip), Some((start, left))) = (self.strip(), self.ivars().pressed.get()) else {
                return;
            };
            let mouse = event.locationInWindow();
            let by = mouse.x - start.x;
            let is_dragged = strip.ivars().drag.get().is_some();
            if !is_dragged && by.abs() < DRAG_START && (mouse.y - start.y).abs() < DRAG_START {
                return;
            }
            let Some(index) = self.index() else { return };
            let y = strip.convertPoint_fromView(mouse, None).y;
            strip.drag(Drag {
                index,
                left: left + by,
                outside: y < -TEAR_OFF || y > strip.height() + TEAR_OFF,
            });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let pressed = self.ivars().pressed.take();
            let (Some(strip), Some(_)) = (self.strip(), pressed) else { return };
            if strip.ivars().drag.get().is_some() {
                let mouse = strip.window().map(|w| w.convertPointToScreen(event.locationInWindow()));
                strip.drop_tab(mouse.unwrap_or(NSPoint::ZERO));
            } else {
                self.select();
            }
        }

        /// The middle button closes a tab.
        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            let inside = self.contains(event.locationInWindow());
            if event.buttonNumber() == 2 && inside && !self.ivars().solo.get() {
                self.close(CloseScope::Tab);
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.context_menu()
        }

        #[unsafe(method(qwerttyTabClose:))]
        fn close_this(&self, _sender: Option<&AnyObject>) {
            self.close(CloseScope::Tab);
        }

        #[unsafe(method(qwerttyTabCloseOthers:))]
        fn close_others(&self, _sender: Option<&AnyObject>) {
            self.close(CloseScope::OtherTabs);
        }

        #[unsafe(method(qwerttyTabCloseRight:))]
        fn close_right(&self, _sender: Option<&AnyObject>) {
            self.close(CloseScope::TabsToTheRight);
        }

        #[unsafe(method(qwerttyTabToNewWindow:))]
        fn to_new_window(&self, _sender: Option<&AnyObject>) {
            if let Some((controller, tab)) = self.target() {
                controller.move_tab_to_new_window(tab);
            }
        }

        #[unsafe(method(qwerttyTabOverview:))]
        fn overview(&self, _sender: Option<&AnyObject>) {
            // `toggleTabOverview:` does nothing when it is called like this.
            if let Some(group) = self.window().and_then(|window| window.tabGroup()) {
                group.setOverviewVisible(true);
            }
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_press(&self) -> bool {
            self.select();
            true
        }
    }
);

impl TabItem {
    fn new(mtm: MainThreadMarker, tab: TabId) -> Retained<Self> {
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        // The end of a path or a command says as much as its start.
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        label.setAccessibilityElement(false);
        let close = button(mtm, "xmark", "Close Tab", sel!(qwerttyTabClose:));
        // SAFETY: reading a constant of the framework.
        let weight = unsafe { NSFontWeightRegular };
        close.setSymbolConfiguration(Some(
            &NSImageSymbolConfiguration::configurationWithPointSize_weight(CLOSE_SYMBOL, weight),
        ));
        close.setWantsLayer(true);
        close.setHidden(true);

        let this = Self::alloc(mtm).set_ivars(TabItemIvars {
            tab,
            label: label.clone(),
            close: close.clone(),
            shown: RefCell::new(None),
            solo: Cell::new(false),
            hovered: Cell::new(false),
            on_close: Cell::new(false),
            area: OnceCell::new(),
            pressed: Cell::new(None),
        });
        // SAFETY: the designated initializer of NSView.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.setTitle(&NSString::new());
        this.setBordered(false);
        // The focus stays in the terminal.
        this.setRefusesFirstResponder(true);
        // SAFETY: the button doesn't keep its target alive, but is only used inside of it.
        unsafe { close.setTarget(Some(&this)) };
        this.addSubview(&label);
        this.addSubview(&close);
        this.setAccessibilityElement(true);
        // SAFETY: reading constants of the framework.
        unsafe {
            this.setAccessibilityRole(Some(NSAccessibilityRadioButtonRole));
            this.setAccessibilitySubrole(Some(NSAccessibilityTabButtonSubrole));
        }
        this
    }

    fn strip(&self) -> Option<Retained<TabStrip>> {
        // SAFETY: the views are in use on the main thread only, and each keeps its subviews alive.
        let clip = unsafe { self.superview() }?;
        unsafe { clip.superview() }?.downcast::<TabStrip>().ok()
    }

    /// The controller and the tab that this shows, unless the tab is gone from the strip.
    fn target(&self) -> Option<(Controller, TabId)> {
        let controller = self.strip()?.ivars().controller.clone();
        Some((controller, self.ivars().tab))
    }

    /// The place of the tab in the strip.
    fn index(&self) -> Option<usize> {
        let strip = self.strip()?;
        let items = strip.ivars().items.borrow();
        items.iter().position(|item| std::ptr::eq(&**item, self))
    }

    fn has_mouse(&self) -> bool {
        self.window().is_some_and(|window| {
            let mouse = window.mouseLocationOutsideOfEventStream();
            self.contains(mouse)
        })
    }

    /// Whether `point`, in the window, is on the tab.
    fn contains(&self, point: NSPoint) -> bool {
        let point = self.convertPoint_fromView(point, None);
        let size = self.bounds().size;
        (0.0..size.width).contains(&point.x) && (0.0..size.height).contains(&point.y)
    }

    fn select(&self) {
        if let Some((controller, tab)) = self.target() {
            controller.show_tab(tab);
        }
    }

    fn close(&self, scope: CloseScope) {
        if let Some((controller, tab)) = self.target() {
            controller.close_confirmed(tab, scope);
        }
    }

    fn show(&self, tab: &StripTab, strip: &Strip, colors: StripColors) {
        let ivars = self.ivars();
        let selected = tab.id == strip.selected;
        let solo = strip.is_solo();
        ivars.solo.set(solo);
        let with_subtitle = match strip.subtitle.as_str() {
            "" => tab.title.clone(),
            subtitle => format!("{} — {subtitle}", tab.title),
        };
        let text = if solo { &with_subtitle } else { &tab.title };
        let text = NSString::from_str(text);
        let looks_selected = selected || ivars.hovered.get();
        ivars.label.setStringValue(&text);
        ivars.label.setTextColor(Some(&color(if looks_selected {
            colors.text
        } else {
            colors.dim
        })));
        if let Some(layer) = ivars.close.layer() {
            // Over the end of the title.
            layer.setBackgroundColor(Some(&color(colors.bar).CGColor()));
        }
        let tooltip = if selected { &with_subtitle } else { &tab.title };
        self.setToolTip(Some(&NSString::from_str(tooltip)));
        let spoken = match tab.bell {
            true => format!("{}, bell", tab.title),
            false => tab.title.clone(),
        };
        self.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
        // SAFETY: a radio button has a number as its value.
        unsafe {
            self.setAccessibilityValue(Some(&NSNumber::new_isize(selected.into())));
        }
        *ivars.shown.borrow_mut() = Some((tab.clone(), colors, selected));
        self.update_close_button();
        self.lay_out();
        NSView::setNeedsDisplay(self, true);
    }

    fn set_hovered(&self, hovered: bool) {
        self.ivars().hovered.set(hovered);
        if !hovered {
            self.ivars().on_close.set(false);
        }
        self.update_close_button();
        let shown = self.ivars().shown.borrow();
        if let Some((_, colors, selected)) = shown.as_ref() {
            let text = if hovered || *selected {
                colors.text
            } else {
                colors.dim
            };
            self.ivars().label.setTextColor(Some(&color(text)));
        }
    }

    fn update_close_button(&self) {
        let ivars = self.ivars();
        ivars
            .close
            .setHidden(ivars.solo.get() || !ivars.hovered.get());
        // Quiet until the mouse is on it.
        let shown = ivars.shown.borrow();
        if let Some((_, colors, _)) = shown.as_ref() {
            let on_close = ivars.on_close.get();
            let tint = if on_close { colors.text } else { colors.dim };
            ivars.close.setContentTintColor(Some(&color(tint)));
        }
    }

    /// The mouse is at `mouse`, in the window.
    fn point_at_close_button(&self, mouse: NSPoint) {
        let ivars = self.ivars();
        let on_close = self.convertPoint_fromView(mouse, None).x >= ivars.close.frame().origin.x;
        if ivars.on_close.replace(on_close) != on_close {
            self.update_close_button();
        }
    }

    /// Where the title starts, after the dot of the bell.
    fn title_start(&self) -> f64 {
        let shown = self.ivars().shown.borrow();
        let bell = shown.as_ref().is_some_and(|(tab, ..)| tab.bell);
        PADDING + if bell { DOT + 6.0 } else { 0.0 }
    }

    /// The space that the whole title needs. The intrinsic size of a label leaves out the margins
    /// that its cell draws, which would cut the title off.
    fn title_size(&self) -> NSSize {
        let label = &self.ivars().label;
        let size = label.cell().map_or(NSSize::ZERO, |cell| cell.cellSize());
        NSSize::new(size.width.ceil(), size.height.ceil())
    }

    /// The width that shows the whole title.
    fn natural_width(&self) -> f64 {
        self.title_start() + self.title_size().width + PADDING
    }

    fn lay_out(&self) {
        let ivars = self.ivars();
        let NSSize { width, height } = self.bounds().size;
        let start = self.title_start();
        let text = self.title_size().height;
        let y = ((height - text) / 2.0).round();
        ivars
            .label
            .setFrame(rect(start, y, width - start - PADDING, text));
        let close = rect(
            width - CLOSE_BUTTON,
            4.0,
            CLOSE_BUTTON,
            height - 4.0 - LINE - 2.0,
        );
        ivars.close.setFrame(close);
    }

    fn context_menu(&self) -> Option<Retained<NSMenu>> {
        let strip = self.strip()?;
        let index = self.index()?;
        let tabs = strip.items().len();
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        for entry in tab_menu(index, tabs) {
            let action = match entry.does {
                TabMenuAction::Close => sel!(qwerttyTabClose:),
                TabMenuAction::CloseOthers => sel!(qwerttyTabCloseOthers:),
                TabMenuAction::CloseToTheRight => sel!(qwerttyTabCloseRight:),
                TabMenuAction::MoveToNewWindow => sel!(qwerttyTabToNewWindow:),
                TabMenuAction::ShowAll => sel!(qwerttyTabOverview:),
            };
            let item = strip.menu_item(entry.title, action, self);
            item.setEnabled(entry.enabled);
            super::menus::show_symbol(&item, entry.symbol);
            menu.addItem(&item);
        }
        Some(menu)
    }

    /// Whether the title is cut off (smoke/test).
    pub(super) fn is_cut_off(&self) -> bool {
        let label = &self.ivars().label;
        // AppKit gives the frame that would show all of it, or nothing if it is all there.
        let whole = label.cell().map_or(NSRect::ZERO, |cell| {
            cell.expansionFrameWithFrame_inView(label.bounds(), label)
        });
        whole.size.width > 0.0
    }

    /// Whether the dot of the bell is there (smoke/test).
    pub(super) fn has_bell(&self) -> bool {
        self.title_start() > PADDING
    }

    /// The title as the user sees it, if it isn't cut off (smoke/test).
    pub(super) fn title(&self) -> String {
        self.ivars().label.stringValue().to_string()
    }
}

impl Controller {
    /// Select `tab` in its window, and bring that to the front.
    pub(super) fn show_tab(&self, tab: TabId) {
        let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
        if let Some(window) = window {
            show_window(&window);
        }
    }

    /// Bring every strip up to date.
    pub(super) fn refresh_tab_strips(&self) {
        let updates = {
            let state = self.0.borrow();
            let mut updates: Vec<(Retained<TabStrip>, Strip)> = Vec::new();
            let mut done: Vec<TabId> = Vec::new();
            for (id, tab) in &state.tabs {
                if tab.strip.is_none() || done.contains(id) {
                    continue;
                }
                let group = state.tabs_in_window(*id, tab);
                let tabs: Vec<StripTab> =
                    group.iter().map(|(id, tab)| tab.for_strip(*id)).collect();
                for (id, tab) in group {
                    done.push(id);
                    let Some(strip) = &tab.strip else { continue };
                    let background = tab.focused_surface().map(|s| s.default_bg);
                    updates.push((
                        strip.clone(),
                        Strip {
                            tabs: tabs.clone(),
                            selected: id,
                            subtitle: tab.last_subtitle.borrow().clone(),
                            active: tab.window.isMainWindow(),
                            background: background.unwrap_or((0x18, 0x18, 0x18)),
                        },
                    ));
                }
            }
            updates
        };
        for (view, strip) in updates {
            view.show(strip);
        }
    }

    /// Put `tab` at `index` in its window, and select it. Port of `onMoveTab`
    /// (`TerminalController.swift`).
    fn move_tab(&self, tab: TabId, index: usize) {
        let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
        let Some((window, group)) = window.and_then(|w| w.tabGroup().map(|group| (w, group)))
        else {
            return;
        };
        let windows = group.windows().to_vec();
        let from = windows.iter().position(|other| *other == window);
        if let (Some(from), Some(target)) = (from, windows.get(index))
            && from != index
        {
            let order = if index < from {
                NSWindowOrderingMode::Below
            } else {
                NSWindowOrderingMode::Above
            };
            NSAnimationContext::beginGrouping();
            NSAnimationContext::currentContext().setDuration(0.0);
            align_tabs(&window);
            group.removeWindow(&window);
            add_tab(target, &window, order);
            NSAnimationContext::endGrouping();
        }
        show_window(&window);
    }

    /// Move `tab` to the window whose strip is at `mouse` on the screen, or to a new window there.
    fn tear_off_tab(&self, tab: TabId, mouse: NSPoint) {
        let mtm = self.0.borrow().mtm;
        let window = self.0.borrow().tabs.get(&tab).map(|t| t.window.clone());
        let Some(window) = window else { return };
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(mouse, 0, mtm);
        let target = {
            let state = self.0.borrow();
            let mut tabs = state.tabs.iter();
            let found = tabs.find(|(_, t)| {
                let top = t.window.frame().origin.y + t.window.frame().size.height;
                let strip = t.strip.as_ref().map_or(0.0, |strip| strip.height());
                t.window.windowNumber() == number && mouse.y > top - strip
            });
            // At the end, like a new tab.
            found.and_then(|(id, t)| {
                let group = state.tabs_in_window(*id, t);
                let is_here = group.iter().any(|(id, _)| *id == tab);
                group
                    .last()
                    .filter(|_| !is_here)
                    .map(|(_, t)| t.window.clone())
            })
        };
        align_tabs(&window);
        if let Some(target) = target {
            add_tab(&target, &window, NSWindowOrderingMode::Above);
            show_window(&window);
            return;
        }
        if self.move_tab_to_new_window(tab) {
            // The mouse stays on the title.
            window.setFrameTopLeftPoint(NSPoint::new(mouse.x - 110.0, mouse.y + 16.0));
        }
    }
}

impl ControllerState {
    /// The tabs of the window that `tab` is in, in order.
    fn tabs_in_window<'a>(&'a self, id: TabId, tab: &'a Tab) -> Vec<(TabId, &'a Tab)> {
        let Some(windows) = tab.window.tabbedWindows() else {
            return vec![(id, tab)];
        };
        let tab_of = |window: Retained<NSWindow>| {
            let mut tabs = self.tabs.iter();
            tabs.find(|(_, t)| t.window == window)
                .map(|(id, t)| (*id, t))
        };
        windows.iter().filter_map(tab_of).collect()
    }
}

impl Tab {
    fn for_strip(&self, id: TabId) -> StripTab {
        let title = self.last_title.borrow();
        let bell = self.bell_ringing.get();
        // The strip has a dot for the bell.
        let shown = title.strip_prefix(BELL_PREFIX).unwrap_or(&title);
        StripTab {
            id,
            title: match shown {
                "" => "qwertty-term".to_string(),
                shown => shown.to_string(),
            },
            bell,
            progress: self.focused_surface().and_then(|s| s.progress),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Tabs come and go while a menu is open or a mouse button is down. This runs on the main
    /// thread, called by the test of key events, and shows no window.
    pub(in crate::app) fn check(controller: &Controller, tab: TabId) {
        let strip = controller.0.borrow().tabs[&tab].strip.clone().unwrap();
        let before = strip.ivars().shown.borrow().clone().unwrap();
        let [first, second, third, fourth] = [101, 102, 103, 104].map(TabId);
        let show = |ids: &[TabId]| {
            let tabs = ids.iter().map(|&id| StripTab {
                id,
                ..before.tabs[0].clone()
            });
            strip.show(Strip {
                tabs: tabs.collect(),
                selected: ids[0],
                ..before.clone()
            });
        };
        let target = |item: &TabItem| item.target().map(|(_, tab)| tab);
        let shown = || -> Vec<_> { strip.items().iter().map(|item| target(item)).collect() };

        show(&[first, second, third]);
        let item = strip.items()[1].clone();
        let menu = item.context_menu().unwrap();
        let of_menu = || {
            let close = menu.itemAtIndex(0).unwrap();
            assert_eq!(close.title().to_string(), "Close Tab");
            target(&close.target().unwrap().downcast::<TabItem>().unwrap())
        };
        assert_eq!(of_menu(), Some(second));

        // The tooltip has a tracking area too. The strip needs its own to hear of the mouse.
        assert!(item.toolTip().is_some());
        item.updateTrackingAreas();
        item.updateTrackingAreas();
        let areas = item.trackingAreas().to_vec().into_iter();
        let is_owner = |area: &NSTrackingArea| {
            let owner = area
                .owner()
                .and_then(|owner| owner.downcast::<TabItem>().ok());
            owner.is_some_and(|owner| std::ptr::eq(&*owner, &*item))
        };
        assert_eq!(areas.filter(|area| is_owner(area)).count(), 1);

        // macOS must not move the window when a tab is dragged. Only AppKit knows what it does in a
        // title bar, and this is what it asks each view: the part that can't move the window.
        assert!(!item.acceptsFirstResponder());
        let selector = sel!(_opaqueRectForWindowMoveWhenInTitlebar);
        if item.respondsToSelector(selector) {
            // SAFETY: the method has no arguments, and returns a rectangle.
            let fixed: NSRect =
                unsafe { msg_send![&*item, _opaqueRectForWindowMoveWhenInTitlebar] };
            assert_eq!(fixed, item.bounds());
            assert!(fixed.size.width > 0.0);
        }

        // It looks like a tab. The first is the selected one, with a line at the bottom.
        assert!(!item.wantsUpdateLayer());
        let line_of = |item: &TabItem| {
            let image = item
                .bitmapImageRepForCachingDisplayInRect(item.bounds())
                .unwrap();
            item.cacheDisplayInRect_toBitmapImageRep(item.bounds(), &image);
            let (x, y) = (image.pixelsWide() / 2, image.pixelsHigh() - 1);
            let color = image.colorAtX_y(x, y).unwrap();
            (
                color.redComponent(),
                color.greenComponent(),
                color.blueComponent(),
            )
        };
        let near = |(r, g, b): (f64, f64, f64), (r2, g2, b2): Rgb| {
            let is_near = |a: f64, b: u8| (a - f64::from(b) / 255.0).abs() < 0.1;
            is_near(r, r2) && is_near(g, g2) && is_near(b, b2)
        };
        let colors = strip.colors().unwrap();
        assert!(near(line_of(&strip.items()[0]), colors.accent));
        assert!(near(line_of(&item), colors.bar));

        let close = &item.ivars().close;
        assert!(close.isHidden());
        item.set_hovered(true);
        assert!(!close.isHidden());
        let is_tint = |rgb| *close.contentTintColor().unwrap() == *color(rgb);
        let at = |x: f64| item.convertPoint_toView(NSPoint::new(x, 10.0), None);
        item.point_at_close_button(at(5.0));
        assert!(is_tint(colors.dim));
        item.point_at_close_button(at(item.bounds().size.width - 5.0));
        assert!(is_tint(colors.text));
        item.set_hovered(false);
        assert!(close.isHidden());

        // The tab before it ends: the menu is still for the same tab.
        show(&[second, third]);
        assert_eq!(of_menu(), Some(second));
        assert_eq!(item.index(), Some(0));
        assert_eq!(shown(), [Some(second), Some(third)]);

        // Tabs change places, and there is a new one. The views are in the same order.
        show(&[fourth, third, second]);
        assert_eq!(of_menu(), Some(second));
        assert_eq!(shown(), [Some(fourth), Some(third), Some(second)]);
        let views = strip.ivars().clip.subviews().to_vec();
        let tabs = views
            .into_iter()
            .map(|view| view.downcast::<TabItem>().unwrap());
        let tabs: Vec<_> = tabs.map(|item| target(&item)).collect();
        assert_eq!(tabs, shown());

        // The tab itself ends: the menu does nothing.
        show(&[fourth, third]);
        assert_eq!(of_menu(), None);
        assert_eq!(item.index(), None);
        strip.show(before.clone());
    }
}
