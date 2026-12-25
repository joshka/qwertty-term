//! The tab strip smoke (`QWERTTY_TERM_SMOKE_TABSTRIP`): real windows in a real tab group.

use objc2_app_kit::{NSEvent, NSEventMask};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode};

use super::*;

fn check(ok: bool, what: &str) {
    if !ok {
        eprintln!("FAIL: tab strip smoke — {what}");
        std::process::exit(1);
    }
}

/// Let the app work for `seconds`. Unlike `AppDelegate::spin` this takes the user's events too:
/// macOS shows a beach ball for an app with the focus that doesn't.
fn wait(seconds: f64) {
    let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    // SAFETY: reading a constant of the framework.
    let mode = unsafe { NSDefaultRunLoopMode };
    let next = || {
        app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            mode,
            true,
        )
    };
    while let Some(event) = next() {
        app.sendEvent(&event);
    }
}

impl Controller {
    fn strip_of(&self, tab: TabId) -> Retained<TabStrip> {
        let strip = self.0.borrow().tabs.get(&tab).and_then(|t| t.strip.clone());
        check(strip.is_some(), "a tab has no strip");
        strip.unwrap()
    }

    fn titles(&self, tab: TabId) -> Vec<String> {
        let items = self.strip_of(tab).items();
        items.iter().map(|item| item.title()).collect()
    }

    /// Check that the strip has the place of the title bar, and the panes have the rest.
    fn check_place(&self, tab: TabId) {
        let state = self.0.borrow();
        let t = &state.tabs[&tab];
        let strip = t.strip.as_ref().unwrap().height();
        let window = t.window.frame().size.height;
        let title_bar = window - t.window.contentLayoutRect().size.height;
        let place = format!("strip {strip}, title bar {title_bar}, window {window}");
        check(
            strip == title_bar,
            &format!("macOS shows a tab bar: {place}"),
        );
        let panes = t.container.frame();
        check(
            panes.origin.y == 0.0 && panes.size.height + strip == window,
            &format!("the panes don't fill the rest: {panes:?}, {place}"),
        );
    }

    /// Press the mouse on the tab at `index` in the strip of `tab`, move it by `by`, and let go.
    fn mouse(&self, tab: TabId, index: usize, by: (f64, f64)) {
        let item = self.strip_of(tab).items()[index].clone();
        let window = item.window().unwrap();
        let start = item.convertPoint_toView(NSPoint::new(12.0, 12.0), None);
        let event = |kind, x: f64, y: f64| {
            // SAFETY: the arguments have the types of the method, and no context is allowed.
            let event: Option<Retained<NSEvent>> = unsafe {
                msg_send![
                    objc2::class!(NSEvent),
                    mouseEventWithType: kind,
                    location: NSPoint::new(start.x + x, start.y + y),
                    modifierFlags: NSEventModifierFlags::empty(),
                    timestamp: 0.0_f64,
                    windowNumber: window.windowNumber(),
                    context: std::ptr::null::<AnyObject>(),
                    eventNumber: 0_isize,
                    clickCount: 1_isize,
                    pressure: 1.0_f32,
                ]
            };
            event.unwrap()
        };
        item.mouseDown(&event(NSEventType::LeftMouseDown, 0.0, 0.0));
        if by != (0.0, 0.0) {
            for share in [0.5, 1.0] {
                let (x, y) = (by.0 * share, by.1 * share);
                item.mouseDragged(&event(NSEventType::LeftMouseDragged, x, y));
                wait(0.05);
                let (frame, room) = (item.frame(), self.strip_of(tab).visible_width());
                check(
                    frame.origin.x >= 0.0 && frame.origin.x + frame.size.width <= room + 0.5,
                    &format!("the dragged tab is out of view: {frame:?}"),
                );
            }
        }
        item.mouseUp(&event(NSEventType::LeftMouseUp, by.0, by.1));
        wait(0.2);
    }
}

impl AppDelegate {
    /// Click, drag, tear off and close tabs. Exits 0/1.
    pub(super) fn run_tab_strip_smoke(&self) {
        let controller = &self.ivars().controller;
        let name = |tab: TabId, title: &str| {
            let surface = controller.0.borrow().tabs[&tab].tree.focused();
            let osc = format!("\x1b]2;{title}\x07");
            controller.feed_surface_output(tab, surface, osc.as_bytes());
        };

        // A lone tab is a title.
        let first = controller.active_tab().unwrap();
        name(first, "alpha");
        wait(0.2);
        check(controller.titles(first) == ["alpha"], "a lone tab");
        controller.check_place(first);

        // Every window of the group shows all tabs.
        let mut tabs = vec![first];
        for title in ["beta", "gamma", "delta"] {
            let tab = controller.new_tab_in(*tabs.last().unwrap()).unwrap();
            name(tab, title);
            tabs.push(tab);
            wait(0.2);
        }
        for &tab in &tabs {
            let titles = controller.titles(tab);
            check(
                titles == ["alpha", "beta", "gamma", "delta"],
                &format!("four tabs, but {titles:?}"),
            );
            controller.check_place(tab);
        }
        let strip = controller.strip_of(first);
        check(!strip.is_crowded(), "four tabs fit");
        let cut_off = strip.items().iter().any(|item| item.is_cut_off());
        check(!cut_off, "a title is cut off although there is room");

        // A bell on another tab is a dot, not a part of the title.
        controller.feed_surface_output(first, SurfaceId(0), b"\x07");
        wait(0.1);
        let bell = controller.strip_of(tabs[3]).items()[0].clone();
        check(bell.has_bell() && bell.title() == "alpha", "the bell");

        // A click selects.
        controller.mouse(tabs[3], 0, (0.0, 0.0));
        let window = controller.0.borrow().tabs[&first].window.clone();
        let selected = || window.tabGroup().and_then(|group| group.selectedWindow());
        check(
            selected().as_deref() == Some(&*window),
            "a click selects a tab",
        );

        // Dragging changes the order, in every strip.
        controller.mouse(first, 0, (400.0, 0.0));
        for &tab in &tabs {
            let titles = controller.titles(tab);
            check(
                titles == ["beta", "gamma", "delta", "alpha"],
                &format!("alpha dragged to the end, but {titles:?}"),
            );
            controller.check_place(tab);
        }
        controller.mouse(first, 3, (-60.0, 0.0));
        let titles = controller.titles(first);
        check(
            titles == ["beta", "gamma", "alpha", "delta"],
            &format!("alpha dragged back by one, but {titles:?}"),
        );

        // Dragging a tab away gives it a window.
        controller.mouse(first, 2, (0.0, -200.0));
        wait(0.3);
        check(controller.titles(first) == ["alpha"], "alpha on its own");
        check(
            controller.titles(tabs[1]) == ["beta", "gamma", "delta"],
            "the tabs that alpha left",
        );
        controller.check_place(first);
        controller.check_place(tabs[1]);
        controller.close_tab(first);

        if std::env::var("QWERTTY_TERM_SMOKE_TABSTRIP").as_deref() == Ok("fullscreen") {
            self.check_full_screen(tabs[1]);
        }

        // Many tabs shrink, and then scroll to the selected one.
        for number in 0..12 {
            let tab = controller.new_tab_in(*tabs.last().unwrap()).unwrap();
            name(tab, &format!("~/projects/number-{number}/crates/terminal"));
            tabs.push(tab);
            wait(0.05);
        }
        wait(0.3);
        let last = *tabs.last().unwrap();
        let strip = controller.strip_of(last);
        check(strip.is_crowded(), "15 tabs don't fit");
        let index = controller
            .tabs_of_window(last)
            .iter()
            .position(|&t| t == last);
        let item = strip.items()[index.unwrap()].clone();
        check(item.is_cut_off(), "a long title fits");
        let item = item.frame();
        check(
            item.origin.x >= 0.0 && item.origin.x + item.size.width <= strip.visible_width() + 0.5,
            &format!("the selected tab is out of view: {item:?}"),
        );

        // Closing one selects another, and all strips follow.
        controller.close_tab(last);
        wait(0.2);
        for &tab in &tabs[1..tabs.len() - 1] {
            check(controller.titles(tab).len() == 14, "one tab less");
            controller.check_place(tab);
        }

        println!(
            "OK: tab strip smoke — clicked, dragged, tore off and closed tabs, and macOS never \
             showed its own tab bar"
        );
        std::process::exit(0);
    }

    /// Full screen and the tab overview, which need the focus.
    fn check_full_screen(&self, tab: TabId) {
        let controller = &self.ivars().controller;
        controller.show_tab(tab);
        wait(0.3);
        let window = controller.0.borrow().tabs[&tab].window.clone();
        check(window.isKeyWindow(), "the window has no focus");
        let start = || controller.strip_of(tab).start();
        let beside_buttons = start();

        window.toggleFullScreen(None);
        wait(2.0);
        let is_full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        check(is_full, "no full screen");
        let strip = controller.strip_of(tab).frame();
        let panes = controller.0.borrow().tabs[&tab].container.frame().size;
        let height = window.frame().size.height;
        check(
            strip.size.height > 0.0 && panes.height + strip.size.height == height,
            &format!("full screen of {height}: panes {panes:?}, strip {strip:?}"),
        );
        check(start() < beside_buttons, "a gap for no window buttons");
        let new = controller.new_tab_in(tab).unwrap();
        wait(0.5);
        check(
            controller.titles(new).len() == 4,
            "a new tab in full screen",
        );
        controller.close_tab(new);
        wait(0.3);
        controller.show_tab(tab);
        window.toggleFullScreen(None);
        wait(2.0);
        controller.check_place(tab);
        check(start() == beside_buttons, "the window buttons are back");

        // A tab dropped on the strip of another window goes there.
        let size = |tab: TabId| controller.0.borrow().tabs[&tab].window.frame().size;
        let before = size(tab);
        let other = controller.new_window().unwrap();
        wait(0.3);
        let other_window = controller.0.borrow().tabs[&other].window.clone();
        let corner = window.frame().origin;
        let top = corner.y + window.frame().size.height;
        other_window.setFrameTopLeftPoint(NSPoint::new(corner.x + 40.0, top - 200.0));
        controller.show_tab(tab);
        controller.show_tab(other);
        wait(0.3);
        controller.mouse(tab, 1, (300.0, -200.0));
        check(
            controller
                .titles(other)
                .last()
                .is_some_and(|t| t == "gamma"),
            &format!("dropped on another strip: {:?}", controller.titles(other)),
        );
        check(
            controller.titles(tab).len() == 2,
            "the tabs that gamma left",
        );
        check(
            size(other) == before,
            &format!("the other window went from {before:?} to {:?}", size(other)),
        );
        controller.mouse(other, 1, (300.0, 200.0));
        check(controller.titles(tab).len() == 3, "gamma is back");
        check(
            size(tab) == before,
            &format!("the window went from {before:?} to {:?}", size(tab)),
        );
        controller.close_tab(other);
        controller.show_tab(tab);
        wait(0.3);

        let group = window.tabGroup().unwrap();
        group.setOverviewVisible(true);
        wait(1.0);
        check(group.isOverviewVisible(), "no tab overview");
        group.setOverviewVisible(false);
        wait(1.0);
        check(!group.isOverviewVisible(), "the tab overview stays");
        controller.check_place(tab);
    }
}
