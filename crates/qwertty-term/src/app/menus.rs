//! The menu bar as AppKit has it, made from [`crate::menu`].

use objc2::available;
use objc2::runtime::NSObject;
use objc2_app_kit::{
    NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName,
    NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionVersion, NSControlStateValueOff,
    NSControlStateValueOn, NSEvent, NSImage, NSText,
};
use objc2_foundation::{NSMutableDictionary, NSNotificationCenter};
use qwertty_term_input::binding::action::CloseTabMode;
use qwertty_term_input::binding::{Action, Set};

use super::*;
use crate::keybind::Chord;
use crate::menu::{
    Command, Entry, MenuState, PaneState, Role, Shortcut, SystemCommand, commands, menu_bar,
    moves_the_cursor_in_text, symbol,
};

/// AppKit has no constant for this. It posts it for its own menus too, such as the one of a tab.
const MENU_WILL_OPEN: &str = "NSMenuWillOpenNotification";

/// Where the help item leads.
const HELP: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "#readme");

pub struct MenuTargetIvars {
    controller: Controller,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[name = "QwerttyTermMenuTarget"]
    #[ivars = MenuTargetIvars]
    #[thread_kind = MainThreadOnly]
    /// Performs the items of the menu bar.
    pub struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    impl MenuTarget {
        #[unsafe(method(qwerttyMenuAction:))]
        fn perform(&self, item: &NSMenuItem) {
            if let Some(Command::Action(action)) = command_of(item) {
                self.ivars().controller.perform_menu_action(&action);
            }
        }

        #[unsafe(method(qwerttyShowAbout:))]
        fn show_about(&self, _item: &NSMenuItem) {
            show_about(self.mtm());
        }

        #[unsafe(method(qwerttyShowHelp:))]
        fn show_help(&self, _item: &NSMenuItem) {
            if let Err(err) = std::process::Command::new("open").arg(HELP).spawn() {
                eprintln!("cannot open {HELP}: {err}");
            }
        }

        // The Dock doesn't pass on the item, so its items have methods of their own.
        #[unsafe(method(qwerttyDockNewWindow:))]
        fn dock_new_window(&self, _sender: Option<&AnyObject>) {
            self.perform_from_dock(&Action::NewWindow);
        }

        #[unsafe(method(qwerttyDockNewTab:))]
        fn dock_new_tab(&self, _sender: Option<&AnyObject>) {
            self.perform_from_dock(&Action::NewTab);
        }

        #[unsafe(method(qwerttyMenuWillOpen:))]
        fn menu_will_open(&self, notification: &NSNotification) {
            let menu = notification.object().and_then(|menu| menu.downcast::<NSMenu>().ok());
            if let Some(menu) = menu {
                self.add_to_tab_menu(&menu);
            }
        }

        #[unsafe(method(qwerttyCloseTabsToTheRight:))]
        fn close_tabs_to_the_right(&self, item: &NSMenuItem) {
            let tab = TabId(item.tag() as u64);
            let controller = &self.ivars().controller;
            controller.close_confirmed(tab, CloseScope::TabsToTheRight);
        }

        /// AppKit asks this before it shows an item, and before it performs its shortcut.
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            if item.action() == Some(sel!(qwerttyCloseTabsToTheRight:)) {
                let tab = TabId(item.tag() as u64);
                return self.ivars().controller.has_tabs_to_the_right(tab).into();
            }
            match command_of(item) {
                Some(Command::Action(action)) => self.ivars().controller.validate(item, &action),
                _ => true,
            }
        }
    }
);

impl MenuTarget {
    fn perform_from_dock(&self, action: &Action) {
        self.ivars().controller.perform_menu_action(action);
        if !background_mode() {
            // The app can be behind others, and the Dock doesn't bring it to the front.
            NSApplication::sharedApplication(self.mtm()).activate();
        }
    }

    /// Add an item to the menu that macOS shows for a right click on a tab. Port of
    /// `configureTabContextMenuIfNeeded` in upstream's `TerminalWindow.swift`.
    fn add_to_tab_menu(&self, menu: &NSMenu) {
        let index_of = |selector: Sel| {
            let mut items = menu.itemArray().into_iter();
            items.position(|item| item.action() == Some(selector))
        };
        let (Some(close), Some(close_others)) = (
            index_of(sel!(performClose:)),
            index_of(sel!(performCloseOtherTabs:)),
        ) else {
            return;
        };
        // The items of macOS act on the tab under the mouse, which need not be the selected one.
        let window = menu
            .itemAtIndex(close as isize)
            .and_then(|item| item.target()?.downcast::<NSWindow>().ok());
        let tab = window.and_then(|window| self.ivars().controller.tab_of_window(&window));
        let Some(tab) = tab else { return };

        // macOS uses one menu for all tabs, and validates its items before this. An item from the
        // last time would show the state of the tab that the menu was for then.
        let action = sel!(qwerttyCloseTabsToTheRight:);
        if let Some(old) = index_of(action) {
            menu.removeItemAtIndex(old as isize);
        }
        let item = new_item(self.mtm(), "Close Tabs to the Right", action, Some(self));
        item.setTag(tab.0 as isize);
        item.setEnabled(self.ivars().controller.has_tabs_to_the_right(tab));
        let close_tabs = symbol(&Command::Action(Action::CloseTab(CloseTabMode::Right)));
        show_symbol(&item, close_tabs);
        // As upstream, for a menu in which all items that close have the same symbol.
        if let Some(item) = menu.itemAtIndex(close_others as isize) {
            show_symbol(&item, close_tabs);
        }
        menu.insertItem_atIndex(&item, close_others as isize + 1);
    }
}

/// An item without a shortcut. Without a target, AppKit looks for an object that has the method.
fn new_item(
    mtm: MainThreadMarker,
    title: &str,
    selector: Sel,
    target: Option<&MenuTarget>,
) -> Retained<NSMenuItem> {
    let title = NSString::from_str(title);
    // SAFETY: the target, or an object of AppKit, has a method for the selector. The target is that
    // of the main menu, which lives as long as the app.
    unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &title,
            Some(selector),
            &NSString::new(),
        );
        item.setTarget(target.map(|target| target.as_ref()));
        item
    }
}

pub struct MainMenuIvars {
    controller: Controller,
    /// Menu items don't keep their target alive.
    target: Retained<MenuTarget>,
}

define_class!(
    // SAFETY: NSMenu can be subclassed, and there is no Drop.
    #[unsafe(super(NSMenu))]
    #[name = "QwerttyTermMainMenu"]
    #[ivars = MainMenuIvars]
    #[thread_kind = MainThreadOnly]
    pub struct MainMenu;

    impl MainMenu {
        /// Windows get a key first, so a pane with the focus has had its chance to run a shortcut.
        /// If it didn't, the key is for the program: Command+K must do nothing in an editor.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let chord = crate::view::chord_from_nsevent(event);
            // SAFETY: the method of the superclass has this signature.
            !self.ivars().controller.is_key_for_focused_view(chord)
                && unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

/// The command of an item that [`MainMenu::new`] made.
fn command_of(item: &NSMenuItem) -> Option<Command> {
    let index = usize::try_from(item.tag()).ok()?.checked_sub(1)?;
    commands().into_iter().nth(index)
}

/// The selector of an item, and whether AppKit's own objects perform it. Those are the ones that
/// AppKit would otherwise add to the menus itself.
fn selector(command: &Command) -> (Sel, bool) {
    let native = match command {
        Command::Action(action) => match action {
            Action::NextTab => sel!(selectNextTab:),
            Action::PreviousTab => sel!(selectPreviousTab:),
            Action::MoveTabToNewWindow => sel!(moveTabToNewWindow:),
            Action::ToggleFullscreen => sel!(toggleFullScreen:),
            _ => return (sel!(qwerttyMenuAction:), false),
        },
        Command::System(command) => match command {
            SystemCommand::About => return (sel!(qwerttyShowAbout:), false),
            SystemCommand::Help => return (sel!(qwerttyShowHelp:), false),
            SystemCommand::Hide => sel!(hide:),
            SystemCommand::HideOthers => sel!(hideOtherApplications:),
            SystemCommand::ShowAll => sel!(unhideAllApplications:),
            SystemCommand::Minimize => sel!(performMiniaturize:),
            SystemCommand::ZoomWindow => sel!(performZoom:),
            SystemCommand::BringAllToFront => sel!(arrangeInFront:),
        },
    };
    (native, true)
}

impl MainMenu {
    pub(super) fn new(mtm: MainThreadMarker, controller: Controller) -> Retained<Self> {
        let target = mtm.alloc().set_ivars(MenuTargetIvars {
            controller: controller.clone(),
        });
        // SAFETY: NSObject's `init` has this signature.
        let target: Retained<MenuTarget> = unsafe { msg_send![super(target), init] };
        let main = mtm.alloc().set_ivars(MainMenuIvars { controller, target });
        // SAFETY: `initWithTitle:` is the designated initializer of NSMenu.
        let main: Retained<Self> =
            unsafe { msg_send![super(main), initWithTitle: &*NSString::new()] };

        let mut tag = 0;
        for menu in menu_bar() {
            let submenu = main.submenu(menu.title, menu.entries, &mut tag);
            main.addItem(&submenu);
        }
        main.show_shortcuts(&main.ivars().controller.0.borrow().keybinds);
        main
    }

    /// An item that opens a menu with `entries`. `tag` is the tag of the last item so far.
    fn submenu(&self, title: &str, entries: Vec<Entry>, tag: &mut isize) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let title = NSString::from_str(title);
        let menu = NSMenu::initWithTitle(mtm.alloc(), &title);
        for entry in entries {
            let item = match entry {
                Entry::Item(title, command) => {
                    *tag += 1;
                    self.item(&title, &command, *tag)
                }
                Entry::Separator => NSMenuItem::separatorItem(mtm),
                Entry::Submenu(title, symbol, entries) => {
                    let item = self.submenu(title, entries, tag);
                    show_symbol(&item, Some(symbol));
                    item
                }
            };
            menu.addItem(&item);
        }
        let item = NSMenuItem::new(mtm);
        item.setTitle(&title);
        item.setSubmenu(Some(&menu));
        item
    }

    fn item(&self, title: &str, command: &Command, tag: isize) -> Retained<NSMenuItem> {
        let (selector, is_native) = selector(command);
        let target = (!is_native).then_some(&*self.ivars().target);
        let item = new_item(self.mtm(), title, selector, target);
        item.setTag(tag);
        show_symbol(&item, symbol(command));
        item
    }

    /// What the Dock shows above its own items.
    pub(super) fn dock_menu(&self) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.mtm());
        for (title, selector) in [
            ("New Window", sel!(qwerttyDockNewWindow:)),
            ("New Tab", sel!(qwerttyDockNewTab:)),
        ] {
            let target = Some(&*self.ivars().target);
            menu.addItem(&new_item(self.mtm(), title, selector, target));
        }
        menu
    }

    /// Make the items show the shortcuts in `set`.
    pub(super) fn show_shortcuts(&self, set: &Set) {
        fn visit(menu: &NSMenu, show: &dyn Fn(&NSMenuItem, &Command)) {
            for item in menu.itemArray() {
                if let Some(submenu) = item.submenu() {
                    visit(&submenu, show);
                }
                // AppKit has added items of its own.
                if let Some(command) = command_of(&item)
                    && item.action() == Some(selector(&command).0)
                {
                    show(&item, &command);
                }
            }
        }
        visit(self, &|item, command| {
            let shortcut = match command {
                Command::Action(action) => {
                    Shortcut::for_action(set, action, crate::view::character_of_key)
                }
                Command::System(command) => command
                    .shortcut()
                    .filter(|shortcut| !shortcut.is_taken(set)),
            };
            show_shortcut(item, shortcut);
            if let Command::Action(Action::CloseTab(CloseTabMode::This) | Action::CloseAllWindows) =
                command
            {
                item.setAlternate(is_variant_of_item_above(item));
            }
        });
    }

    /// Tell AppKit which menus it adds to, and hear of the menus that it shows for tabs. For this,
    /// the menu must be the app's main menu.
    pub(super) fn register(&self, app: &NSApplication) {
        // SAFETY: the target has this method, and the center forgets an observer that is gone.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &self.ivars().target,
                sel!(qwerttyMenuWillOpen:),
                Some(&NSString::from_str(MENU_WILL_OPEN)),
                None,
            );
        }
        for (menu, item) in menu_bar().iter().zip(self.itemArray()) {
            let submenu = item.submenu();
            match menu.role {
                Role::Windows => app.setWindowsMenu(submenu.as_deref()),
                Role::Help => app.setHelpMenu(submenu.as_deref()),
                Role::Other => {}
            }
        }
    }
}

/// Show a symbol of the system beside an item. As upstream (`NSMenuItem+Extension.swift`), only
/// from macOS 26 on, where menus have them.
pub(crate) fn show_symbol(item: &NSMenuItem, name: Option<&str>) {
    if available!(macos = 26.0)
        && let Some(name) = name
    {
        let name = NSString::from_str(name);
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None);
        item.setImage(image.as_deref());
    }
}

/// Whether the shortcut of `item` is that of the item above it with more modifiers. Only then can
/// AppKit show it in place of that one while these are held. Otherwise both must show.
fn is_variant_of_item_above(item: &NSMenuItem) -> bool {
    // SAFETY: the menu is alive, as it has this item.
    let Some(menu) = (unsafe { item.menu() }) else {
        return false;
    };
    let Some(above) = menu.itemAtIndex(menu.indexOfItem(item) - 1) else {
        return false;
    };
    let (flags, flags_above) = (
        item.keyEquivalentModifierMask(),
        above.keyEquivalentModifierMask(),
    );
    !item.keyEquivalent().is_empty()
        && item.keyEquivalent() == above.keyEquivalent()
        && flags != flags_above
        && flags.contains(flags_above)
}

fn show_shortcut(item: &NSMenuItem, shortcut: Option<Shortcut>) {
    let mut flags = NSEventModifierFlags::empty();
    if let Some(shortcut) = shortcut {
        let mods = shortcut.mods;
        for (is_held, flag) in [
            (mods.shift, NSEventModifierFlags::Shift),
            (mods.ctrl, NSEventModifierFlags::Control),
            (mods.alt, NSEventModifierFlags::Option),
            (mods.super_, NSEventModifierFlags::Command),
        ] {
            if is_held {
                flags |= flag;
            }
        }
    }
    let key = shortcut.map_or_else(String::new, |shortcut| shortcut.key.to_string());
    item.setKeyEquivalent(&NSString::from_str(&key));
    item.setKeyEquivalentModifierMask(flags);
    let may_translate = !shortcut.is_some_and(|shortcut| shortcut.is_physical);
    item.setAllowsAutomaticKeyEquivalentLocalization(may_translate);
    item.setAllowsAutomaticKeyEquivalentMirroring(may_translate);
}

/// The standard About window. Without an app bundle, macOS doesn't know the name and version, and
/// shows the icon of the file instead of the one in the Dock.
fn show_about(mtm: MainThreadMarker) {
    let name = NSString::from_str("qwertty-term");
    let version = NSString::from_str(env!("CARGO_PKG_VERSION"));
    let none = NSString::new();
    // SAFETY: these are constants of AppKit.
    let keys = unsafe {
        [
            NSAboutPanelOptionApplicationName,
            NSAboutPanelOptionApplicationVersion,
            // The build number, which there is none of.
            NSAboutPanelOptionVersion,
        ]
    };
    let app = NSApplication::sharedApplication(mtm);
    let options = NSMutableDictionary::<NSString, AnyObject>::from_slices(
        &keys,
        &[&*name as &AnyObject, &*version, &*none],
    );
    if let Some(icon) = app.applicationIconImage() {
        // SAFETY: this is a constant of AppKit.
        options.insert(unsafe { NSAboutPanelOptionApplicationIcon }, &icon);
    }
    // SAFETY: the values have the types that these options ask for.
    unsafe { app.orderFrontStandardAboutPanelWithOptions(options.cast_unchecked()) };
}

/// The menu bar, if there is one yet.
pub(super) fn main_menu(mtm: MainThreadMarker) -> Option<Retained<MainMenu>> {
    let menu = NSApplication::sharedApplication(mtm).mainMenu()?;
    menu.downcast::<MainMenu>().ok()
}

impl Controller {
    /// Show the shortcuts of the config in the menu bar, if there is one.
    pub(super) fn sync_menu_shortcuts(&self) {
        let mtm = self.0.borrow().mtm;
        if let Some(menu) = main_menu(mtm) {
            menu.show_shortcuts(&self.0.borrow().keybinds);
        }
    }

    /// The pane that menu items act on: the one with the focus in the window with the focus. With
    /// no such window, as when a smoke runs in the background, it is the one used last.
    fn menu_target(&self) -> Option<(TabId, SurfaceId)> {
        let state = self.0.borrow();
        let tab = match NSApplication::sharedApplication(state.mtm).keyWindow() {
            Some(key) => {
                let mut tabs = state.tabs.iter();
                tabs.find(|(_, tab)| tab.window == key).map(|(id, _)| *id)
            }
            None => state.registry.active(),
        }?;
        let bundle = state.tabs.get(&tab)?;
        (!bundle.window.isMiniaturized()).then(|| (tab, bundle.tree.focused()))
    }

    fn has_tabs_to_the_right(&self, tab: TabId) -> bool {
        let tabs = self.tabs_of_window(tab);
        tabs.last().is_some_and(|&last| last != tab)
    }

    fn tab_of_window(&self, window: &NSWindow) -> Option<TabId> {
        let state = self.0.borrow();
        let mut tabs = state.tabs.iter();
        tabs.find(|(_, tab)| *tab.window == *window)
            .map(|(id, _)| *id)
    }

    /// The window with the focus, if it isn't a terminal.
    fn other_key_window(&self) -> Option<Retained<NSWindow>> {
        let state = self.0.borrow();
        let key = NSApplication::sharedApplication(state.mtm).keyWindow()?;
        let is_terminal = state.tabs.values().any(|tab| tab.window == key);
        (!is_terminal).then_some(key)
    }

    /// Set the check mark of `item`, and return whether it can be used.
    fn validate(&self, item: &NSMenuItem, action: &Action) -> bool {
        let state = self.menu_state(action);
        item.setState(if state.is_checked(action) {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        state.is_enabled(action)
    }

    /// What the item for `action` needs to know.
    fn menu_state(&self, action: &Action) -> MenuState {
        let target = self.menu_target();
        MenuState {
            pane: target.and_then(|(tab, surface)| self.pane_menu_state(tab, surface)),
            is_other_window: self.other_key_window().is_some(),
            has_terminals: !self.0.borrow().tabs.is_empty(),
            shows_quick_terminal: self.quick_terminal_visible(),
            // This asks another process, and AppKit validates every item of a menu.
            can_paste_selection: *action == Action::PasteFromSelection
                && crate::clipboard::has_text(&crate::clipboard::selection_pasteboard()),
        }
    }

    pub(crate) fn pane_menu_state(&self, tab: TabId, surface: SurfaceId) -> Option<PaneState> {
        let tabs = self.tabs_of_window(tab);
        let state = self.0.borrow();
        let bundle = state.tabs.get(&tab)?;
        let pane = bundle.surfaces.get(&surface)?;
        let engine = pane.engine();
        Some(PaneState {
            has_selection: engine.selection().is_some(),
            is_alternate_screen: engine.alt_screen_active(),
            is_tmux: pane.display_source().is_some(),
            is_searching: pane.search_is_active(),
            is_split: bundle.tree.len() > 1,
            is_zoomed: bundle.tree.is_zoomed(),
            has_other_tabs: tabs.len() > 1,
            has_tabs_to_the_right: tabs.last().is_some_and(|&last| last != tab),
        })
    }

    /// Do what a menu item says, as its shortcut would.
    pub(super) fn perform_menu_action(&self, action: &Action) {
        if let Some((tab, surface)) = self.menu_target() {
            self.dispatch_keybind_action(tab, surface, action);
            return;
        }
        match action {
            Action::CloseSurface => {
                if let Some(window) = self.other_key_window() {
                    window.performClose(None);
                }
            }
            Action::CloseAllWindows => self.close_confirmed(TabId(0), CloseScope::AllWindows),
            Action::NewTab => {
                // A tab used last can be in a minimized window. This brings it back.
                match self.active_tab() {
                    Some(tab) => self.new_tab_in(tab),
                    None => self.new_window(),
                };
            }
            _ => {
                self.perform_app_action(action);
            }
        }
    }

    /// Whether a key must not run a menu item, because the view with the focus has it: a pane that
    /// didn't run its own shortcut, or the find bar, where Command+Up moves the cursor.
    fn is_key_for_focused_view(&self, chord: Chord) -> bool {
        let Some((tab, _)) = self.menu_target() else {
            return false;
        };
        let state = self.0.borrow();
        let actions = crate::keybind::resolve_actions(&state.keybinds, chord);
        let Some(bundle) = state.tabs.get(&tab) else {
            return false;
        };
        let Some(responder) = bundle.window.firstResponder() else {
            return false;
        };
        let is_in_text = responder.downcast_ref::<NSText>().is_some();
        let is_pane = responder.downcast_ref::<TerminalView>().is_some();
        (is_pane && !actions.is_empty())
            || (is_in_text && actions.iter().any(moves_the_cursor_in_text))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2::ClassType;
    use objc2_app_kit::NSEventType;

    use super::super::input::tests::{event, mouse_event, sent, two_panes};
    use super::*;

    /// The menu with the item `title`, and its place there.
    fn find(menu: &NSMenu, title: &str) -> Option<(Retained<NSMenu>, isize)> {
        for (index, item) in menu.itemArray().iter().enumerate() {
            if let Some(submenu) = item.submenu() {
                if let Some(found) = find(&submenu, title) {
                    return Some(found);
                }
            } else if item.title().to_string() == title {
                // SAFETY: the menu that has this item lives on, and this keeps a reference to it.
                return Some((unsafe { item.menu() }?, index as isize));
            }
        }
        None
    }

    /// Checks the real menu, which isn't shown. This runs on the main thread, called by the test of
    /// key events.
    pub(in crate::app) fn check(controller: &Controller, tab: TabId, view: &TerminalView) {
        const NONE: NSEventModifierFlags = NSEventModifierFlags::empty();
        const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;
        const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;

        let mtm = view.mtm();
        let app = NSApplication::sharedApplication(mtm);
        let menu = MainMenu::new(mtm, controller.clone());
        app.setMainMenu(Some(&menu));
        menu.register(&app);
        let item = |title: &str| {
            let (submenu, index) = find(&menu, title).unwrap_or_else(|| panic!("no {title}"));
            submenu.update();
            submenu.itemAtIndex(index).unwrap()
        };
        let choose = |title: &str| {
            let (submenu, index) = find(&menu, title).unwrap();
            submenu.update();
            submenu.performActionForItemAtIndex(index);
        };
        let shortcut = |title: &str| {
            let item = item(title);
            (
                item.keyEquivalent().to_string(),
                item.keyEquivalentModifierMask(),
            )
        };
        let feed = |bytes: &[u8]| controller.feed_surface_output(tab, view.surface(), bytes);
        let selection = || {
            let state = controller.0.borrow();
            let engine = state.tabs[&tab].surfaces[&view.surface()].engine();
            engine.selection_string()
        };

        // Items act on the pane, and are gray if they can't.
        feed(b"\x1bcone two");
        assert!(!item("Copy").isEnabled());
        choose("Select All");
        assert_eq!(selection().unwrap(), "one two");
        assert!(item("Copy").isEnabled());
        assert!(item("Select Next Split").isEnabled());
        assert!(!item("Close Other Tabs").isEnabled());
        assert_eq!(item("Zoom Split").state(), NSControlStateValueOff);
        choose("Zoom Split");
        assert_eq!(item("Zoom Split").state(), NSControlStateValueOn);
        choose("Zoom Split");
        choose("Find…");
        assert!(item("Hide Find Bar").isEnabled());
        choose("Hide Find Bar");
        assert!(!item("Hide Find Bar").isEnabled());
        sent();

        // Paste Selection needs text in the selection clipboard, which is a private one in tests.
        let selections = crate::clipboard::selection_pasteboard();
        selections.clearContents();
        assert!(!item("Paste Selection").isEnabled());
        assert!(crate::clipboard::write_text(&selections, "text"));
        assert!(item("Paste Selection").isEnabled());

        // Every item that AppKit doesn't perform has a symbol, and the system knows them all.
        for command in commands() {
            let has_own = matches!(command, Command::System(_)) || selector(&command).1;
            let Some(name) = symbol(&command) else {
                assert!(has_own, "{command:?}");
                continue;
            };
            if available!(macos = 26.0) {
                let name = NSString::from_str(name);
                let image =
                    NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None);
                assert!(image.is_some(), "{command:?} {name}");
            }
        }
        if available!(macos = 26.0) {
            assert!(item("Copy").image().is_some());
            for menu in menu.itemArray() {
                for item in menu.submenu().unwrap().itemArray() {
                    let has_image = item.submenu().is_none() || item.image().is_some();
                    assert!(has_image, "{}", item.title());
                }
            }
        }

        // A key that a pane didn't use isn't for the menu either.
        let window = view.window().unwrap();
        assert!(window.makeFirstResponder(Some(view)));
        let content = window.contentView().unwrap();
        let clear = event(NSEventType::KeyDown, COMMAND, "k", 0x28);
        feed(b"\x1b[?1049h");
        assert!(!item("Clear Screen").isEnabled());
        assert!(!content.performKeyEquivalent(&clear));
        assert!(!menu.performKeyEquivalent(&clear));
        feed(b"\x1b[?1049l");
        assert!(content.performKeyEquivalent(&clear));

        // In the find bar, Command+Up moves the cursor, and Command+K isn't special.
        choose("Find…");
        assert!(
            window
                .firstResponder()
                .unwrap()
                .downcast::<NSText>()
                .is_ok()
        );
        let up = event(NSEventType::KeyDown, COMMAND, "\u{f700}", 0x7E);
        assert!(!menu.performKeyEquivalent(&up));
        assert!(menu.performKeyEquivalent(&clear));
        choose("Hide Find Bar");
        sent();

        // The menu of a pane acts on it, also if another one has the focus.
        let pane_menu = || {
            let point = NSPoint::new(1.0, 1.0);
            let click = mouse_event(view, NSEventType::RightMouseDown, NONE, 1, point);
            view.menuForEvent(&click).unwrap()
        };
        let pane_item = |title: &str| {
            let (menu, index) = find(&pane_menu(), title).unwrap();
            menu.itemAtIndex(index).unwrap()
        };
        assert!(pane_item("Clear Screen").isEnabled());
        if available!(macos = 26.0) {
            assert!(pane_item("Clear Screen").image().is_some());
        }
        feed(b"\x1b[?1049h");
        assert!(!pane_item("Clear Screen").isEnabled());
        feed(b"\x1b[?1049l\x1bcthree");
        assert!(find(&pane_menu(), "Copy").is_none());
        let (submenu, index) = find(&pane_menu(), "Select All").unwrap();
        submenu.performActionForItemAtIndex(index);
        assert_eq!(selection().unwrap(), "three");
        assert!(pane_item("Copy").isEnabled());
        sent();

        // A right click reaches AppKit, which shows the menu, unless the program gets the mouse. Here
        // AppKit's part only counts, so that no menu opens.
        {
            static PASSED_ON: AtomicUsize = AtomicUsize::new(0);
            extern "C-unwind" fn count(_: &NSView, _: Sel, _: &NSEvent) {
                PASSED_ON.fetch_add(1, Ordering::Relaxed);
            }
            let method = NSView::class()
                .instance_method(sel!(rightMouseDown:))
                .unwrap();
            // SAFETY: `count` has the signature of the method, and the original is put back below.
            let original = unsafe {
                method.set_implementation(std::mem::transmute::<
                    extern "C-unwind" fn(&NSView, Sel, &NSEvent),
                    objc2::runtime::Imp,
                >(count))
            };
            let right_click = || {
                let point = NSPoint::new(1.0, 1.0);
                view.rightMouseDown(&mouse_event(
                    view,
                    NSEventType::RightMouseDown,
                    NONE,
                    1,
                    point,
                ));
                PASSED_ON.load(Ordering::Relaxed)
            };
            assert_eq!(right_click(), 1);
            feed(b"\x1b[?1000h");
            assert_eq!(right_click(), 1);
            feed(b"\x1b[?1000l");
            // SAFETY: this is the implementation that the method had.
            unsafe { method.set_implementation(original) };
            sent();
        }

        // A right click on a tab opens a menu of macOS, which gets one more item, also when it is
        // shown again. Other menus don't.
        let tab_menu = NSMenu::new(mtm);
        let add = |title: &str, selector| {
            let item = new_item(mtm, title, selector, None);
            // SAFETY: the window outlives the menu.
            unsafe { item.setTarget(Some(&window)) };
            tab_menu.addItem(&item);
        };
        let open = || {
            // SAFETY: the object of this notification is a menu.
            unsafe {
                NSNotificationCenter::defaultCenter().postNotificationName_object(
                    &NSString::from_str(MENU_WILL_OPEN),
                    Some(&tab_menu),
                );
            }
            let items = tab_menu.itemArray();
            items
                .iter()
                .map(|item| item.title().to_string())
                .collect::<Vec<_>>()
        };
        add("Close Tab", sel!(performClose:));
        assert_eq!(open(), ["Close Tab"]);
        add("Close Other Tabs", sel!(performCloseOtherTabs:));
        add("Show All Tabs", sel!(toggleTabOverview:));
        for _ in 0..2 {
            assert_eq!(
                open(),
                [
                    "Close Tab",
                    "Close Other Tabs",
                    "Close Tabs to the Right",
                    "Show All Tabs"
                ]
            );
        }
        // AppKit validates the items before the menu opens, so an old item would show an old state.
        let old = tab_menu.itemAtIndex(2).unwrap();
        old.setTag(99);
        open();
        let tab_item = tab_menu.itemAtIndex(2).unwrap();
        assert_ne!(tab_item, old);
        assert_eq!(tab_item.tag(), tab.0 as isize);
        assert!(!tab_item.isEnabled());
        tab_menu.update();
        assert!(!tab_item.isEnabled());

        // Close Tab shows in place of Close while Option is held, and Close All Windows in place of
        // Close Window. The shortcut of such an item also works in the
        // find bar, where no pane handles it.
        assert!(item("Close Tab").isAlternate());
        assert!(!item("Close").isAlternate());
        assert!(item("Close All Windows").isAlternate());
        assert!(!item("Close Window").isAlternate());
        let (other, _) = two_panes(controller, mtm);
        choose("Find…");
        controller.set_close_confirm_hook(Some(true));
        let command_option = COMMAND | NSEventModifierFlags::Option;
        let close_tab = event(NSEventType::KeyDown, command_option, "w", 0x0D);
        assert!(menu.performKeyEquivalent(&close_tab));
        assert!(!controller.0.borrow().tabs.contains_key(&other));
        assert_eq!(controller.active_tab(), Some(tab));
        sent();

        // The shortcuts are those of the config, also after it is loaded again.
        assert_eq!(shortcut("New Window"), ("n".into(), COMMAND));
        assert_eq!(shortcut("Close Window"), ("w".into(), COMMAND | SHIFT));
        assert_eq!(shortcut("Previous Prompt"), ("\u{f700}".into(), COMMAND));
        assert_eq!(shortcut("Split Up"), (String::new(), NONE));
        controller.apply_config(&crate::config::Config {
            keybind: vec![
                "cmd+n=unbind".into(),
                "cmd+shift+u=new_split:up".into(),
                "cmd+alt+w=unbind".into(),
            ],
            ..Default::default()
        });
        assert_eq!(shortcut("New Window"), (String::new(), NONE));
        assert_eq!(shortcut("Split Up"), ("u".into(), COMMAND | SHIFT));
        assert!(
            !item("Close Tab").isAlternate(),
            "it needs a place of its own"
        );
        controller.apply_config(&crate::config::Config::default());
        assert!(item("Close Tab").isAlternate());

        // AppKit adds its own items to some menus, but not a second one for tabs or full screen.
        let mut selectors = Vec::new();
        for top in menu.itemArray() {
            let submenu = top.submenu().unwrap();
            submenu.update();
            selectors.extend(submenu.itemArray().iter().filter_map(|item| item.action()));
        }
        for selector in [
            sel!(selectNextTab:),
            sel!(selectPreviousTab:),
            sel!(moveTabToNewWindow:),
            sel!(toggleFullScreen:),
            sel!(performMiniaturize:),
        ] {
            let count = selectors.iter().filter(|&&other| other == selector).count();
            assert_eq!(count, 1, "{selector:?}");
        }
    }
}
