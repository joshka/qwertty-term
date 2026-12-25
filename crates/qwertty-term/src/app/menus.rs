//! The menu bar as AppKit has it, made from [`crate::menu`].

use objc2::runtime::NSObject;
use objc2_app_kit::{
    NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
    NSAboutPanelOptionVersion, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSText,
};
use objc2_foundation::NSDictionary;
use qwertty_term_input::binding::{Action, Set};

use super::*;
use crate::keybind::Chord;
use crate::menu::{
    Command, Entry, MenuState, PaneState, Role, Shortcut, SystemCommand, commands, menu_bar,
    moves_the_cursor_in_text,
};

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

        /// AppKit asks this before it shows an item, and before it performs its shortcut.
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            match command_of(item) {
                Some(Command::Action(action)) => self.ivars().controller.validate(item, &action),
                _ => true,
            }
        }
    }
);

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
                Entry::Submenu(title, entries) => self.submenu(title, entries, tag),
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
        let title = NSString::from_str(title);
        // SAFETY: the target below, or an object of AppKit, has a method for the selector.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                self.mtm().alloc(),
                &title,
                Some(selector),
                &NSString::new(),
            )
        };
        item.setTag(tag);
        if !is_native {
            // SAFETY: the target lives as long as the menu.
            unsafe { item.setTarget(Some(&self.ivars().target)) };
        }
        item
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
        });
    }

    /// Tell AppKit which menus it adds to. For this, the menu must be the app's main menu.
    pub(super) fn register(&self, app: &NSApplication) {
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

/// The standard About window. Without an app bundle, macOS doesn't know the name and version.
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
    let options = NSDictionary::from_slices(&keys, &[&*name, &*version, &*none]);
    // SAFETY: the values have the types that these options ask for.
    unsafe {
        NSApplication::sharedApplication(mtm)
            .orderFrontStandardAboutPanelWithOptions(options.cast_unchecked());
    }
}

impl Controller {
    /// Show the shortcuts of the config in the menu bar, if there is one.
    pub(super) fn sync_menu_shortcuts(&self) {
        let mtm = self.0.borrow().mtm;
        let menu = NSApplication::sharedApplication(mtm).mainMenu();
        if let Some(menu) = menu.and_then(|menu| menu.downcast::<MainMenu>().ok()) {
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

    fn pane_menu_state(&self, tab: TabId, surface: SurfaceId) -> Option<PaneState> {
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
                if self
                    .active_tab()
                    .and_then(|tab| self.new_tab_in(tab))
                    .is_none()
                {
                    self.new_window();
                }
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
    use objc2_app_kit::NSEventType;

    use super::super::input::tests::{event, sent};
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

        // The shortcuts are those of the config, also after it is loaded again.
        assert_eq!(shortcut("New Window"), ("n".into(), COMMAND));
        assert_eq!(shortcut("Close Window"), ("w".into(), COMMAND | SHIFT));
        assert_eq!(shortcut("Previous Prompt"), ("\u{f700}".into(), COMMAND));
        assert_eq!(shortcut("Split Up"), (String::new(), NONE));
        controller.apply_config(&crate::config::Config {
            keybind: vec!["cmd+n=unbind".into(), "cmd+shift+u=new_split:up".into()],
            ..Default::default()
        });
        assert_eq!(shortcut("New Window"), (String::new(), NONE));
        assert_eq!(shortcut("Split Up"), ("u".into(), COMMAND | SHIFT));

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
