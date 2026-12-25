//! What is in the menus, and when an item can be used.
//!
//! This is only data, so that it can be tested without AppKit. `crate::app::menus` turns it into
//! an `NSMenu`. An item runs the same [`Action`] as a shortcut from the config, and shows the
//! shortcut that the config has for it.

use qwertty_term_input::binding::action::{
    CloseTabMode, CopyToClipboard, NavigateSearch, ResizeSplit, SplitDirection,
    SplitFocusDirection, SplitResizeDirection,
};
use qwertty_term_input::binding::{Action, Set, Trigger, TriggerKey};
use qwertty_term_input::key::Key;

use crate::tabkeys::TabMods;

/// The name of the app in its menus.
const APP: &str = "qwertty-term";

/// A command that macOS performs. It has no action in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemCommand {
    About,
    Hide,
    HideOthers,
    ShowAll,
    Minimize,
    ZoomWindow,
    BringAllToFront,
    Help,
}

impl SystemCommand {
    /// The shortcut that Mac users expect. The user's own shortcuts come first.
    pub fn shortcut(self) -> Option<Shortcut> {
        let command = TabMods {
            super_: true,
            ..TabMods::default()
        };
        let (key, mods) = match self {
            SystemCommand::Hide => ('h', command),
            SystemCommand::HideOthers => (
                'h',
                TabMods {
                    alt: true,
                    ..command
                },
            ),
            SystemCommand::Minimize => ('m', command),
            _ => return None,
        };
        Some(Shortcut {
            key,
            mods,
            is_physical: false,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The action of a shortcut.
    Action(Action),
    System(SystemCommand),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Item(String, Command),
    Separator,
    /// A title, a symbol as in [`symbol`], and the items.
    Submenu(&'static str, &'static str, Vec<Entry>),
}

/// What macOS adds to a menu, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The list of open windows.
    Windows,
    /// A field that searches all menus.
    Help,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub title: &'static str,
    pub role: Role,
    pub entries: Vec<Entry>,
}

fn item(title: &str, action: Action) -> Entry {
    Entry::Item(title.to_string(), Command::Action(action))
}

fn system(title: impl Into<String>, command: SystemCommand) -> Entry {
    Entry::Item(title.into(), Command::System(command))
}

/// The menu bar. It has the items of upstream's `MainMenu.xib` that the app can do, and others for
/// actions that upstream has only as shortcuts.
pub fn menu_bar() -> Vec<Menu> {
    use Entry::{Separator, Submenu};
    let resize = |direction| {
        Action::ResizeSplit(ResizeSplit {
            direction,
            amount: 10,
        })
    };
    let menu = |title, entries| Menu {
        title,
        role: Role::Other,
        entries,
    };

    vec![
        menu(
            APP,
            vec![
                system(format!("About {APP}"), SystemCommand::About),
                Separator,
                item("Settings…", Action::OpenConfig),
                item("Reload Configuration", Action::ReloadConfig),
                Separator,
                system(format!("Hide {APP}"), SystemCommand::Hide),
                system("Hide Others", SystemCommand::HideOthers),
                system("Show All", SystemCommand::ShowAll),
                Separator,
                Entry::Item(format!("Quit {APP}"), Command::Action(Action::Quit)),
            ],
        ),
        menu(
            "Shell",
            vec![
                item("New Window", Action::NewWindow),
                item("New Tab", Action::NewTab),
                Separator,
                item("Split Right", Action::NewSplit(SplitDirection::Right)),
                item("Split Left", Action::NewSplit(SplitDirection::Left)),
                item("Split Down", Action::NewSplit(SplitDirection::Down)),
                item("Split Up", Action::NewSplit(SplitDirection::Up)),
                Separator,
                item("Close", Action::CloseSurface),
                item("Close Tab", Action::CloseTab(CloseTabMode::This)),
                item("Close Other Tabs", Action::CloseTab(CloseTabMode::Other)),
                item(
                    "Close Tabs to the Right",
                    Action::CloseTab(CloseTabMode::Right),
                ),
                item("Close Window", Action::CloseWindow),
                item("Close All Windows", Action::CloseAllWindows),
            ],
        ),
        menu(
            "Edit",
            vec![
                item("Copy", Action::CopyToClipboard(CopyToClipboard::DEFAULT)),
                item("Paste", Action::PasteFromClipboard),
                item("Paste Selection", Action::PasteFromSelection),
                item("Select All", Action::SelectAll),
                Separator,
                Submenu(
                    "Find",
                    "text.page.badge.magnifyingglass",
                    vec![
                        item("Find…", Action::StartSearch),
                        item("Find Next", Action::NavigateSearch(NavigateSearch::Next)),
                        item(
                            "Find Previous",
                            Action::NavigateSearch(NavigateSearch::Previous),
                        ),
                        Separator,
                        item("Hide Find Bar", Action::EndSearch),
                        Separator,
                        item("Use Selection for Find", Action::SearchSelection),
                        item("Jump to Selection", Action::ScrollToSelection),
                    ],
                ),
                Separator,
                item("Clear Screen", Action::ClearScreen),
                item("Reset Terminal", Action::Reset),
            ],
        ),
        menu(
            "View",
            vec![
                item("Reset Font Size", Action::ResetFontSize),
                item("Increase Font Size", Action::IncreaseFontSize(1.0)),
                item("Decrease Font Size", Action::DecreaseFontSize(1.0)),
                Separator,
                item("Scroll to Top", Action::ScrollToTop),
                item("Scroll to Bottom", Action::ScrollToBottom),
                item("Scroll Page Up", Action::ScrollPageUp),
                item("Scroll Page Down", Action::ScrollPageDown),
                Separator,
                item("Previous Prompt", Action::JumpToPrompt(-1)),
                item("Next Prompt", Action::JumpToPrompt(1)),
                Separator,
                item("Quick Terminal", Action::ToggleQuickTerminal),
                Separator,
                item("Enter Full Screen", Action::ToggleFullscreen),
            ],
        ),
        Menu {
            title: "Window",
            role: Role::Windows,
            entries: vec![
                system("Minimize", SystemCommand::Minimize),
                system("Zoom", SystemCommand::ZoomWindow),
                Separator,
                item("Show Previous Tab", Action::PreviousTab),
                item("Show Next Tab", Action::NextTab),
                item("Move Tab to New Window", Action::MoveTabToNewWindow),
                Separator,
                item("Zoom Split", Action::ToggleSplitZoom),
                item(
                    "Select Previous Split",
                    Action::GotoSplit(SplitFocusDirection::Previous),
                ),
                item(
                    "Select Next Split",
                    Action::GotoSplit(SplitFocusDirection::Next),
                ),
                Submenu(
                    "Select Split",
                    "rectangle.split.2x1",
                    vec![
                        item(
                            "Select Split Above",
                            Action::GotoSplit(SplitFocusDirection::Up),
                        ),
                        item(
                            "Select Split Below",
                            Action::GotoSplit(SplitFocusDirection::Down),
                        ),
                        item(
                            "Select Split Left",
                            Action::GotoSplit(SplitFocusDirection::Left),
                        ),
                        item(
                            "Select Split Right",
                            Action::GotoSplit(SplitFocusDirection::Right),
                        ),
                    ],
                ),
                Submenu(
                    "Resize Split",
                    "arrow.left.and.right",
                    vec![
                        item("Equalize Splits", Action::EqualizeSplits),
                        Separator,
                        item("Move Divider Up", resize(SplitResizeDirection::Up)),
                        item("Move Divider Down", resize(SplitResizeDirection::Down)),
                        item("Move Divider Left", resize(SplitResizeDirection::Left)),
                        item("Move Divider Right", resize(SplitResizeDirection::Right)),
                    ],
                ),
                Separator,
                system("Bring All to Front", SystemCommand::BringAllToFront),
            ],
        },
        Menu {
            title: "Help",
            role: Role::Help,
            entries: vec![system(format!("{APP} Help"), SystemCommand::Help)],
        },
    ]
}

/// The commands of the menu bar in order. An `NSMenuItem` has the place of its command here, plus
/// one, as its tag.
pub fn commands() -> Vec<Command> {
    fn collect(entries: Vec<Entry>, commands: &mut Vec<Command>) {
        for entry in entries {
            match entry {
                Entry::Item(_, command) => commands.push(command),
                Entry::Separator => {}
                Entry::Submenu(_, _, entries) => collect(entries, commands),
            }
        }
    }
    let mut commands = Vec::new();
    for menu in menu_bar() {
        collect(menu.entries, &mut commands);
    }
    commands
}

/// What decides which items can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuState {
    /// The pane that the items act on. There is none if another window has the focus, such as the
    /// About window.
    pub pane: Option<PaneState>,
    /// Whether a window that isn't a terminal has the focus.
    pub is_other_window: bool,
    /// Whether there are terminals, also if none has the focus.
    pub has_terminals: bool,
    pub shows_quick_terminal: bool,
    /// Whether there is text in the selection clipboard.
    pub can_paste_selection: bool,
}

/// What a pane and its tab can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaneState {
    pub has_selection: bool,
    /// Whether a program such as an editor has the whole screen.
    pub is_alternate_screen: bool,
    /// Whether tmux draws this pane. Its text and its history are tmux's.
    pub is_tmux: bool,
    pub is_searching: bool,
    pub is_split: bool,
    pub is_zoomed: bool,
    pub has_other_tabs: bool,
    pub has_tabs_to_the_right: bool,
}

impl MenuState {
    /// Whether `action` would do something now.
    pub fn is_enabled(&self, action: &Action) -> bool {
        match action {
            Action::NewWindow
            | Action::NewTab
            | Action::OpenConfig
            | Action::ReloadConfig
            | Action::ToggleQuickTerminal
            | Action::Quit => true,
            Action::CloseAllWindows => self.has_terminals,
            Action::CloseSurface => self.pane.is_some() || self.is_other_window,
            Action::PasteFromSelection => self.pane.is_some() && self.can_paste_selection,
            _ => self.pane.is_some_and(|pane| pane.is_enabled(action)),
        }
    }

    /// Whether the item for `action` has a check mark.
    pub fn is_checked(&self, action: &Action) -> bool {
        match action {
            Action::ToggleQuickTerminal => self.shows_quick_terminal,
            Action::ToggleSplitZoom => self.pane.is_some_and(|pane| pane.is_zoomed),
            _ => false,
        }
    }
}

impl PaneState {
    /// Whether `action` would do something in this pane now.
    pub fn is_enabled(&self, action: &Action) -> bool {
        match action {
            Action::CopyToClipboard(_) | Action::SearchSelection => self.has_selection,
            Action::ScrollToSelection => self.has_selection && !self.is_tmux,
            Action::ClearScreen => !self.is_tmux && !self.is_alternate_screen,
            Action::SelectAll
            | Action::Reset
            | Action::StartSearch
            | Action::JumpToPrompt(_)
            | Action::ScrollToTop
            | Action::ScrollToBottom
            | Action::ScrollPageUp
            | Action::ScrollPageDown => !self.is_tmux,
            Action::NavigateSearch(_) | Action::EndSearch => self.is_searching,
            Action::GotoSplit(_)
            | Action::ResizeSplit(_)
            | Action::EqualizeSplits
            | Action::ToggleSplitZoom => self.is_split,
            Action::CloseTab(CloseTabMode::Other) => self.has_other_tabs,
            Action::CloseTab(CloseTabMode::Right) => self.has_tabs_to_the_right,
            _ => true,
        }
    }
}

/// A shortcut as a menu shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    /// A character, or AppKit's code for a key such as an arrow.
    pub key: char,
    pub mods: TabMods,
    /// Whether `key` is what the keyboard layout has at a certain place, so that macOS must not
    /// translate it again.
    pub is_physical: bool,
}

impl Shortcut {
    /// The shortcut for `action` in the config, and the last one if there are several. Shortcuts
    /// that a menu can't show don't count, and ones without Command, Control or Option come last:
    /// `escape` also hides the find bar, but looks odd in a menu.
    ///
    /// `typed` returns the character that the keyboard layout has on a key.
    pub fn for_action(
        set: &Set,
        action: &Action,
        typed: impl Fn(Key) -> Option<char>,
    ) -> Option<Shortcut> {
        let mut shortcuts = set
            .triggers(|bound| is_same_command(bound, action))
            .filter_map(|trigger| Shortcut::from_trigger(trigger, &typed));
        let first = shortcuts.next()?;
        let has_modifier = |s: &Shortcut| s.mods.super_ || s.mods.ctrl || s.mods.alt;
        if has_modifier(&first) {
            return Some(first);
        }
        Some(shortcuts.find(has_modifier).unwrap_or(first))
    }

    fn from_trigger(trigger: Trigger, typed: impl Fn(Key) -> Option<char>) -> Option<Shortcut> {
        let (key, is_physical) = match trigger.key {
            TriggerKey::Unicode(codepoint) => (char::from_u32(codepoint)?, false),
            TriggerKey::Physical(key) => match special_key(key) {
                Some(key) => (key, false),
                None => (typed(key)?, true),
            },
            TriggerKey::CatchAll => return None,
        };
        // A menu takes an uppercase letter to mean Shift.
        let key = key.to_lowercase().next()?;
        let mods = trigger.mods;
        Some(Shortcut {
            key,
            mods: TabMods {
                shift: mods.shift,
                ctrl: mods.ctrl,
                alt: mods.alt,
                super_: mods.super_,
            },
            is_physical,
        })
    }

    /// Whether the config uses this shortcut for something.
    pub fn is_taken(self, set: &Set) -> bool {
        let trigger = |key| Trigger {
            key,
            mods: crate::keybind::to_mods(self.mods),
        };
        let unicode = trigger(TriggerKey::Unicode(u32::from(self.key)));
        set.get(unicode).is_some()
            || set.get_chained(unicode).is_some()
            || set.get_leader(unicode).is_some()
    }
}

/// Whether two actions belong to the same menu item. The app ignores the details that differ.
fn is_same_command(a: &Action, b: &Action) -> bool {
    match (a, b) {
        (Action::CopyToClipboard(_), Action::CopyToClipboard(_))
        | (Action::IncreaseFontSize(_), Action::IncreaseFontSize(_))
        | (Action::DecreaseFontSize(_), Action::DecreaseFontSize(_)) => true,
        (Action::ResizeSplit(a), Action::ResizeSplit(b)) => a.direction == b.direction,
        _ => a == b,
    }
}

/// How AppKit writes a key that types no character of its own (`NSUpArrowFunctionKey` and so on).
fn special_key(key: Key) -> Option<char> {
    Some(match key {
        Key::ArrowUp => '\u{f700}',
        Key::ArrowDown => '\u{f701}',
        Key::ArrowLeft => '\u{f702}',
        Key::ArrowRight => '\u{f703}',
        Key::F1 => '\u{f704}',
        Key::F2 => '\u{f705}',
        Key::F3 => '\u{f706}',
        Key::F4 => '\u{f707}',
        Key::F5 => '\u{f708}',
        Key::F6 => '\u{f709}',
        Key::F7 => '\u{f70a}',
        Key::F8 => '\u{f70b}',
        Key::F9 => '\u{f70c}',
        Key::F10 => '\u{f70d}',
        Key::F11 => '\u{f70e}',
        Key::F12 => '\u{f70f}',
        Key::F13 => '\u{f710}',
        Key::F14 => '\u{f711}',
        Key::F15 => '\u{f712}',
        Key::F16 => '\u{f713}',
        Key::F17 => '\u{f714}',
        Key::F18 => '\u{f715}',
        Key::F19 => '\u{f716}',
        Key::F20 => '\u{f717}',
        Key::Delete => '\u{f728}',
        Key::Home => '\u{f729}',
        Key::End => '\u{f72b}',
        Key::PageUp => '\u{f72c}',
        Key::PageDown => '\u{f72d}',
        Key::Backspace => '\u{8}',
        Key::Tab => '\t',
        Key::Enter => '\r',
        Key::Escape => '\u{1b}',
        Key::Space => ' ',
        _ => return None,
    })
}

/// Whether a text field uses the keys of these shortcuts to move its cursor. They must reach it
/// while the user types in the find bar.
pub fn moves_the_cursor_in_text(action: &Action) -> bool {
    matches!(
        action,
        Action::JumpToPrompt(_)
            | Action::ScrollToTop
            | Action::ScrollToBottom
            | Action::ScrollPageUp
            | Action::ScrollPageDown
    )
}

/// The name of the system's symbol for an item. Where upstream has the item, this is its symbol
/// (`setupMenuImages` in `AppDelegate.swift`). AppKit has its own for the items that it performs.
pub fn symbol(command: &Command) -> Option<&'static str> {
    Some(match command {
        Command::System(SystemCommand::About) => "info.circle",
        Command::System(SystemCommand::Help) => "questionmark.circle",
        Command::System(_) => return None,
        Command::Action(action) => match action {
            Action::OpenConfig => "gear",
            Action::ReloadConfig => "arrow.trianglehead.2.clockwise.rotate.90",
            Action::Quit => "power",
            Action::NewWindow => "macwindow.badge.plus",
            Action::NewTab => "macwindow",
            Action::NewSplit(SplitDirection::Right) => "rectangle.righthalf.inset.filled",
            Action::NewSplit(SplitDirection::Left) => "rectangle.leadinghalf.inset.filled",
            Action::NewSplit(SplitDirection::Down) => "rectangle.bottomhalf.inset.filled",
            Action::NewSplit(SplitDirection::Up) => "rectangle.tophalf.inset.filled",
            Action::CloseSurface
            | Action::CloseTab(_)
            | Action::CloseWindow
            | Action::CloseAllWindows
            | Action::EndSearch => "xmark",
            Action::CopyToClipboard(_) => "document.on.document",
            Action::PasteFromClipboard => "document.on.clipboard",
            Action::PasteFromSelection => "doc.on.clipboard.fill",
            Action::SelectAll => "character.textbox",
            Action::StartSearch => "magnifyingglass",
            Action::NavigateSearch(NavigateSearch::Next) => "chevron.down",
            Action::NavigateSearch(NavigateSearch::Previous) => "chevron.up",
            Action::SearchSelection => "text.magnifyingglass",
            Action::ScrollToSelection => "text.viewfinder",
            Action::ClearScreen => "eraser",
            Action::Reset => "arrow.trianglehead.2.clockwise",
            Action::ResetFontSize => "textformat.size",
            Action::IncreaseFontSize(_) => "textformat.size.larger",
            Action::DecreaseFontSize(_) => "textformat.size.smaller",
            Action::ScrollToTop => "arrow.up.to.line",
            Action::ScrollToBottom => "arrow.down.to.line",
            Action::ScrollPageUp => "arrow.up",
            Action::ScrollPageDown => "arrow.down",
            Action::JumpToPrompt(..=0) => "chevron.up",
            Action::JumpToPrompt(_) => "chevron.down",
            Action::ToggleQuickTerminal => "apple.terminal",
            Action::ToggleSplitZoom => "arrow.up.left.and.arrow.down.right",
            Action::GotoSplit(SplitFocusDirection::Previous) => "chevron.backward.2",
            Action::GotoSplit(SplitFocusDirection::Next) => "chevron.forward.2",
            Action::GotoSplit(SplitFocusDirection::Up) => "arrow.up",
            Action::GotoSplit(SplitFocusDirection::Down) => "arrow.down",
            Action::GotoSplit(SplitFocusDirection::Left) => "arrow.left",
            Action::GotoSplit(SplitFocusDirection::Right) => "arrow.right",
            Action::EqualizeSplits => {
                "inset.filled.topleft.topright.bottomleft.bottomright.rectangle"
            }
            Action::ResizeSplit(resize) => match resize.direction {
                SplitResizeDirection::Up => "arrow.up.to.line",
                SplitResizeDirection::Down => "arrow.down.to.line",
                SplitResizeDirection::Left => "arrow.left.to.line",
                SplitResizeDirection::Right => "arrow.right.to.line",
            },
            _ => return None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions() -> Vec<Action> {
        let action = |command| match command {
            Command::Action(action) => Some(action),
            Command::System(_) => None,
        };
        commands().into_iter().filter_map(action).collect()
    }

    /// The titles of the items that can be used, of those that need something.
    fn enabled(state: MenuState) -> Vec<Action> {
        let always = MenuState {
            pane: Some(PaneState::default()),
            ..MenuState::default()
        };
        let mut actions = actions();
        actions.retain(|action| state.is_enabled(action) && !always.is_enabled(action));
        actions
    }

    #[test]
    fn no_command_is_there_twice() {
        let commands = commands();
        for (i, command) in commands.iter().enumerate() {
            assert!(!commands[..i].contains(command), "{command:?}");
        }
    }

    #[test]
    fn no_text_names_another_app() {
        fn check(entries: &[Entry]) {
            for entry in entries {
                match entry {
                    Entry::Item(title, _) => {
                        assert!(!title.to_lowercase().contains("ghostty"), "{title}");
                    }
                    Entry::Separator => {}
                    Entry::Submenu(_, _, entries) => check(entries),
                }
            }
        }
        for menu in menu_bar() {
            check(&menu.entries);
        }
    }

    #[test]
    fn items_need_what_they_act_on() {
        let with = |pane| MenuState {
            pane: Some(pane),
            has_terminals: true,
            ..MenuState::default()
        };
        let none = PaneState::default();
        assert_eq!(enabled(with(none)), [Action::CloseAllWindows]);
        let selection = PaneState {
            has_selection: true,
            ..none
        };
        assert_eq!(
            enabled(with(selection)),
            [
                Action::CloseAllWindows,
                Action::CopyToClipboard(CopyToClipboard::Mixed),
                Action::SearchSelection,
                Action::ScrollToSelection,
            ]
        );
        let tabs = PaneState {
            has_other_tabs: true,
            ..none
        };
        assert_eq!(
            enabled(with(tabs)),
            [
                Action::CloseTab(CloseTabMode::Other),
                Action::CloseAllWindows
            ]
        );
        let searching = PaneState {
            is_searching: true,
            ..none
        };
        assert_eq!(enabled(with(searching)).len(), 1 + 3);
        let split = PaneState {
            is_split: true,
            ..none
        };
        assert_eq!(enabled(with(split)).len(), 1 + 12);
    }

    #[test]
    fn an_editor_keeps_its_screen() {
        let state = |pane| MenuState {
            pane: Some(pane),
            ..MenuState::default()
        };
        let editor = PaneState {
            is_alternate_screen: true,
            ..PaneState::default()
        };
        assert!(state(PaneState::default()).is_enabled(&Action::ClearScreen));
        assert!(!state(editor).is_enabled(&Action::ClearScreen));
    }

    #[test]
    fn another_window_has_no_pane() {
        let state = MenuState {
            is_other_window: true,
            has_terminals: true,
            ..MenuState::default()
        };
        let mut actions = actions();
        actions.retain(|action| state.is_enabled(action));
        assert_eq!(
            actions,
            [
                Action::OpenConfig,
                Action::ReloadConfig,
                Action::Quit,
                Action::NewWindow,
                Action::NewTab,
                Action::CloseSurface,
                Action::CloseAllWindows,
                Action::ToggleQuickTerminal,
            ]
        );
        assert!(!MenuState::default().is_enabled(&Action::CloseSurface));
    }

    #[test]
    fn check_marks_show_what_is_on() {
        let mut state = MenuState::default();
        assert!(!actions().iter().any(|action| state.is_checked(action)));
        state.shows_quick_terminal = true;
        state.pane = Some(PaneState {
            is_zoomed: true,
            ..PaneState::default()
        });
        let mut checked = actions();
        checked.retain(|action| state.is_checked(action));
        assert_eq!(
            checked,
            [Action::ToggleQuickTerminal, Action::ToggleSplitZoom]
        );
    }

    #[cfg(target_os = "macos")]
    mod shortcuts {
        use super::*;
        use crate::keybind::build_set;

        /// The shortcut for `action` as text, on a keyboard whose Z key types W.
        fn shown(config: &[&str], action: Action) -> String {
            let config: Vec<String> = config.iter().map(|entry| entry.to_string()).collect();
            let typed = |key| (key == Key::KeyZ).then_some('w');
            Shortcut::for_action(&build_set(&config), &action, typed).map_or_else(String::new, text)
        }

        fn text(shortcut: Shortcut) -> String {
            let mods = shortcut.mods;
            let mut text = String::new();
            for (is_held, symbol) in [
                (mods.ctrl, '⌃'),
                (mods.alt, '⌥'),
                (mods.shift, '⇧'),
                (mods.super_, '⌘'),
            ] {
                text.extend(is_held.then_some(symbol));
            }
            text.push(match shortcut.key {
                '\u{f700}' => '↑',
                '\u{f701}' => '↓',
                '\r' => '↩',
                '\t' => '⇥',
                key => key,
            });
            text
        }

        #[test]
        fn defaults() {
            for (action, expected) in [
                (Action::NewWindow, "⌘n"),
                (Action::CloseSurface, "⌘w"),
                (Action::CloseTab(CloseTabMode::This), "⌥⌘w"),
                (Action::CloseTab(CloseTabMode::Other), ""),
                (Action::CopyToClipboard(CopyToClipboard::Mixed), "⌘c"),
                (Action::PasteFromClipboard, "⌘v"),
                (Action::PasteFromSelection, "⇧⌘v"),
                (Action::ClearScreen, "⌘k"),
                (Action::EndSearch, "⇧⌘f"),
                (Action::NextTab, "⇧⌘]"),
                (Action::JumpToPrompt(-1), "⌘↑"),
                (Action::ToggleSplitZoom, "⇧⌘↩"),
                (Action::ToggleFullscreen, "⌃⌘f"),
                (Action::ToggleQuickTerminal, "⌘`"),
                (Action::Quit, "⌘q"),
            ] {
                assert_eq!(shown(&[], action.clone()), expected, "{action:?}");
            }
        }

        #[test]
        fn the_config_decides() {
            // Another shortcut, one without a menu's modifiers, and one that sends text.
            assert_eq!(shown(&["ctrl+n=new_window"], Action::NewWindow), "⌃n");
            assert_eq!(shown(&["f5=new_window"], Action::NewWindow), "⌘n");
            assert_eq!(shown(&["cmd+n=text:x"], Action::NewWindow), "");
            // The other default shows if the last one is gone.
            assert_eq!(shown(&["cmd+shift+]=unbind"], Action::NextTab), "⌃⇥");
            assert_eq!(
                shown(&["cmd+`=unbind"], Action::ToggleQuickTerminal),
                "",
                "the app's own default is no exception"
            );
            // Performable ones count too.
            let copy = Action::CopyToClipboard(CopyToClipboard::Mixed);
            let config = ["performable:ctrl+shift+c=copy_to_clipboard:plain"];
            assert_eq!(shown(&config, copy), "⌃⇧c");
            // Sequences and chains aren't shortcuts of one item.
            assert_eq!(shown(&["cmd+n>x=new_tab"], Action::NewWindow), "");
            let chain = ["cmd+n=new_window", "chain=new_tab"];
            assert_eq!(shown(&chain, Action::NewWindow), "");
        }

        #[test]
        fn a_physical_key_shows_what_the_layout_has_there() {
            assert_eq!(shown(&["ctrl+key_z=reset"], Action::Reset), "⌃w");
            assert_eq!(shown(&["ctrl+key_y=reset"], Action::Reset), "");
        }

        #[test]
        fn the_users_shortcuts_come_before_those_of_macos() {
            let hide = SystemCommand::Hide.shortcut().unwrap();
            assert!(!hide.is_taken(&build_set(&[])));
            assert!(hide.is_taken(&build_set(&["cmd+h=text:x".to_string()])));
        }
    }
}
