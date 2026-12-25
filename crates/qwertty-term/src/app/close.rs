//! Closing whole tabs and windows, after asking if programs run in them.

use super::*;

/// What a shortcut closes, seen from the tab it was pressed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseScope {
    Tab,
    OtherTabs,
    TabsToTheRight,
    Window,
    AllWindows,
}

impl CloseScope {
    /// The tabs to close out of `window`, the tabs of the window in the order of its tab bar.
    /// `all` are the tabs of every window.
    fn tabs(self, tab: TabId, window: Vec<TabId>, all: Vec<TabId>) -> Vec<TabId> {
        let position = window.iter().position(|&other| other == tab);
        match self {
            CloseScope::Tab => vec![tab],
            CloseScope::OtherTabs => window.into_iter().filter(|&other| other != tab).collect(),
            CloseScope::TabsToTheRight => {
                let first = position.map_or(window.len(), |position| position + 1);
                window[first..].to_vec()
            }
            CloseScope::Window => window,
            CloseScope::AllWindows => all,
        }
    }

    /// The question to ask if programs run, and what happens if the answer is yes. From upstream's
    /// `TerminalController.swift` (`closeTab`, `closeWindow` and the ones like them).
    fn question(self) -> (&'static str, &'static str) {
        match self {
            CloseScope::Tab => (
                "Close Tab?",
                "The terminal still has a running process. If you close the tab the process will \
                 be killed.",
            ),
            CloseScope::OtherTabs => (
                "Close Other Tabs?",
                "At least one other tab still has a running process. If you close the tab the \
                 process will be killed.",
            ),
            CloseScope::TabsToTheRight => (
                "Close Tabs on the Right?",
                "At least one tab to the right still has a running process. If you close the tab \
                 the process will be killed.",
            ),
            CloseScope::Window => (
                "Close Window?",
                "All terminal sessions in this window will be terminated.",
            ),
            CloseScope::AllWindows => (
                "Close All Windows?",
                "All terminal sessions will be terminated.",
            ),
        }
    }
}

impl Controller {
    /// Close tabs, after asking once if a program runs in any of them.
    pub(super) fn close_confirmed(&self, tab: TabId, scope: CloseScope) {
        // The quick terminal has no tabs, and hides instead of closing its window.
        if tab == QUICK_TERMINAL_TAB && scope != CloseScope::AllWindows {
            match scope {
                CloseScope::Tab => self.close_focused_confirmed(tab),
                CloseScope::Window => self.toggle_quick_terminal(),
                _ => {}
            }
            return;
        }

        let tabs = scope.tabs(tab, self.tabs_of_window(tab), self.tabs_of_all_windows());
        // As when closing the tab with the mouse, one tmux window closes without a question.
        let is_tmux_window = scope == CloseScope::Tab && self.is_tmux_managed_tab(tab);
        let must_ask = !is_tmux_window && tabs.iter().any(|&tab| self.tab_needs_confirm_close(tab));
        let (question, consequence) = scope.question();
        if must_ask && !self.run_close_confirm_alert(question, consequence) {
            return;
        }
        for tab in tabs {
            self.close_tab_or_tmux_window(tab);
        }
    }

    /// The tabs of the window that `tab` is in, in the order of the tab bar.
    pub(super) fn tabs_of_window(&self, tab: TabId) -> Vec<TabId> {
        let state = self.0.borrow();
        let Some(window) = state.tabs.get(&tab).map(|t| &t.window) else {
            return Vec::new();
        };
        let Some(windows) = window.tabbedWindows() else {
            return vec![tab];
        };
        let tab_of = |window: Retained<NSWindow>| {
            let mut tabs = state.tabs.iter();
            tabs.find(|(_, t)| t.window == window).map(|(id, _)| *id)
        };
        windows.iter().filter_map(tab_of).collect()
    }

    /// The tabs of all windows but the quick terminal. The tabs of a `tmux -CC` session are left
    /// out: they go with the tab that runs it, and their programs live on in tmux.
    fn tabs_of_all_windows(&self) -> Vec<TabId> {
        let mut tabs: Vec<TabId> = self.0.borrow().tabs.keys().copied().collect();
        tabs.retain(|&tab| tab != QUICK_TERMINAL_TAB && !self.is_tmux_managed_tab(tab));
        tabs.sort_by_key(|tab| tab.0);
        tabs
    }

    /// Close a tab without asking. For a tmux window this asks tmux, which then has the tab
    /// removed.
    fn close_tab_or_tmux_window(&self, tab: TabId) {
        if let Some((control_tab, control_surface, window_id)) = self.tmux_window_tab(tab) {
            let control = DisplaySource {
                control_tab,
                control_surface,
            };
            self.redirect_tmux_kill_window(control, window_id);
        } else if !self.is_tmux_managed_tab(tab) {
            if let Some(control) = self.tmux_control_surface_of(tab) {
                self.teardown_tmux_control(tab, control);
            }
            self.close_tab(tab);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_picks_its_tabs() {
        let ids = |ids: &[u64]| ids.iter().map(|&id| TabId(id)).collect::<Vec<_>>();
        let tabs =
            |scope: CloseScope, tab| scope.tabs(TabId(tab), ids(&[5, 2, 7]), ids(&[1, 2, 5, 7]));
        assert_eq!(tabs(CloseScope::Tab, 2), ids(&[2]));
        assert_eq!(tabs(CloseScope::OtherTabs, 2), ids(&[5, 7]));
        assert_eq!(tabs(CloseScope::TabsToTheRight, 5), ids(&[2, 7]));
        assert_eq!(tabs(CloseScope::TabsToTheRight, 7), []);
        assert_eq!(tabs(CloseScope::Window, 2), ids(&[5, 2, 7]));
        assert_eq!(tabs(CloseScope::AllWindows, 2), ids(&[1, 2, 5, 7]));
    }
}
