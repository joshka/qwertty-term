//! Shortcuts that act on the terminal of one pane.

use super::*;
use qwertty_term_input::binding::Action;
use qwertty_term_input::binding::action::AdjustSelection;
use qwertty_term_vt::screen::selection::Adjustment;

impl Surface {
    /// Scroll so that `row`, counted from the start of the history, is at the top of the view.
    pub(super) fn scroll_to_row(&mut self, row: usize) {
        let len = self.engine().scrollback_len();
        self.scrollback_offset = len.saturating_sub(row);
    }

    /// Scroll as little as needed to show `row`.
    fn scroll_into_view(&mut self, row: usize) {
        let len = self.engine().scrollback_len();
        let top = len.saturating_sub(self.scrollback_offset);
        if row < top {
            self.scroll_to_row(row);
        } else if row >= top + self.rows {
            self.scroll_to_row(row + 1 - self.rows);
        }
    }

    /// Run `action`, and return whether it did something. `None` if it isn't one of these.
    fn perform(&mut self, action: &Action, copy_on_select: bool) -> Option<bool> {
        let performed = match action {
            Action::ClearScreen => {
                let cleared = self.engine().clear_screen();
                if cleared.is_some() {
                    self.snap_to_bottom();
                }
                if cleared == Some(true) {
                    self.send_pty(b"\x0c");
                }
                cleared.is_some()
            }
            Action::Reset => {
                self.engine().reset();
                self.snap_to_bottom();
                true
            }
            Action::SelectAll => {
                let selected = self.engine().select_all();
                if selected && copy_on_select {
                    let text = self.engine().selection_string();
                    if let Some(text) = text {
                        crate::clipboard::write(&text);
                    }
                }
                true
            }
            Action::AdjustSelection(direction) => {
                let end = self.engine().adjust_selection(adjustment(*direction));
                if let Some(row) = end {
                    self.scroll_into_view(row);
                }
                end.is_some()
            }
            Action::ScrollToSelection => {
                let range = {
                    let engine = self.engine();
                    engine
                        .selection()
                        .and_then(|(start, end, rect)| engine.screen_range(start, end, rect))
                };
                if let Some(range) = range {
                    self.scroll_to_row(range.top_left.1);
                }
                range.is_some()
            }
            Action::ScrollToRow(row) => {
                self.scroll_to_row(*row);
                true
            }
            Action::JumpToPrompt(delta) => {
                let offset = self
                    .engine()
                    .prompt_offset(self.scrollback_offset, isize::from(*delta));
                self.scrollback_offset = offset;
                true
            }
            _ => return None,
        };
        Some(performed)
    }
}

impl Controller {
    /// Run a shortcut that acts on the terminal of `surface`, and return whether it did something.
    /// If not, the key goes to the program. `None` if `action` isn't such a shortcut.
    pub(super) fn perform_terminal_action(
        &self,
        tab: TabId,
        surface: SurfaceId,
        action: &Action,
    ) -> Option<bool> {
        if *action == Action::SearchSelection {
            return Some(self.search_selection(tab, surface));
        }
        let mut state = self.0.borrow_mut();
        let copy_on_select = state.copy_on_select;
        let pane = state.tabs.get_mut(&tab)?.surfaces.get_mut(&surface)?;
        // The engine of a tmux pane's surface is empty.
        if pane.display_source().is_some() {
            return None;
        }
        pane.perform(action, copy_on_select)
    }

    /// Search for the selected text.
    fn search_selection(&self, tab: TabId, surface: SurfaceId) -> bool {
        let text = {
            let state = self.0.borrow();
            let pane = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface));
            pane.and_then(|pane| pane.engine().selection_string())
        };
        let Some(text) = text else {
            return false;
        };
        self.search_start(tab);
        let mut state = self.0.borrow_mut();
        let pane = state
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.surfaces.get_mut(&surface));
        if let Some(pane) = pane {
            if let Some(overlay) = &pane.search_overlay {
                overlay.set_needle(&text);
            }
            pane.search_set_needle(&text);
        }
        true
    }
}

fn adjustment(direction: AdjustSelection) -> Adjustment {
    match direction {
        AdjustSelection::Left => Adjustment::Left,
        AdjustSelection::Right => Adjustment::Right,
        AdjustSelection::Up => Adjustment::Up,
        AdjustSelection::Down => Adjustment::Down,
        AdjustSelection::PageUp => Adjustment::PageUp,
        AdjustSelection::PageDown => Adjustment::PageDown,
        AdjustSelection::Home => Adjustment::Home,
        AdjustSelection::End => Adjustment::End,
        AdjustSelection::BeginningOfLine => Adjustment::BeginningOfLine,
        AdjustSelection::EndOfLine => Adjustment::EndOfLine,
    }
}
