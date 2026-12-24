//! [`ScreenSearch`] — search one screen and keep the results. Port of
//! `src/terminal/search/screen.zig` (Ghostty 1.1.0).
//!
//! The active area changes, so it is searched again on every reload. History mostly doesn't, so its
//! results are kept, and dropped only when their page changes or goes away.

use std::collections::HashMap;

use crate::highlight::{Flattened, Tracked, Untracked};
use crate::page::size::CellCountInt;
use crate::pagelist::{Node, PageList, Pin};
use crate::point::Tag;
use crate::screen::Screen;

use super::active::wrapped_pages_above;
use super::{ActiveSearch, Direction, PageListSearch, SlidingWindow};

/// Searches a screen, following its changes. Port of `ScreenSearch`.
///
/// Every method that takes a [`Screen`] must get the one the search was made for; with another
/// screen the search starts over, and leaves its pins in the old one until that is dropped. Call [`deinit`](Self::deinit) when done: dropping the search
/// leaves its pins in the screen, which then keeps updating them.
pub struct ScreenSearch {
    /// The page list that owns the pins below.
    list_id: u64,
    active: ActiveSearch,
    /// `None` until there is history.
    history: Option<HistorySearch>,
    state: State,
    selected: Option<SelectedMatch>,
    /// Newest first.
    history_results: Vec<Flattened>,
    /// Oldest first.
    active_results: Vec<Flattened>,
    rows: CellCountInt,
    cols: CellCountInt,
}

/// The selected match. Port of `ScreenSearch.SelectedMatch`.
struct SelectedMatch {
    /// The index counting from the newest match.
    index: usize,
    /// Where the match is, kept up to date by the screen.
    highlight: Tracked,
}

/// Port of `ScreenSearch.HistorySearch`.
struct HistorySearch {
    searcher: PageListSearch,
    /// The page the history search started from. When the active area moves on, the pages between
    /// this one and its new start still need a search.
    start_pin: *mut Pin,
    /// The page that `searcher` began with, and its serial. It was in the active area, so the
    /// active search found the matches that touch it, or `extend_history` did after it moved on.
    origin: (*mut Node, u64),
}

/// Where the search is. Port of `ScreenSearch.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Active,
    History,
    /// The history search needs more pages.
    HistoryFeed,
    /// Everything as of the last feed was searched.
    Complete,
}

impl State {
    /// A complete search takes feeds too: they drop stale results and find pages added at the top.
    pub(super) fn needs_feed(self) -> bool {
        matches!(self, State::HistoryFeed | State::Complete)
    }
}

/// What [`ScreenSearch::tick`] did. Port of its result and `TickError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickResult {
    Progress,
    /// Call [`ScreenSearch::feed`] before the next tick.
    FeedRequired,
    Complete,
}

/// Which match to select, wrapping around at the ends. Port of `ScreenSearch.Select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Select {
    /// The next older match, starting with the newest.
    Next,
    /// The next newer match, starting with the oldest.
    Prev,
}

impl ScreenSearch {
    /// Start a search and load the active area. Port of `ScreenSearch.init`.
    pub fn new(screen: &mut Screen, needle: &[u8]) -> ScreenSearch {
        let mut result = ScreenSearch {
            list_id: screen.pages.id(),
            active: ActiveSearch::init(needle),
            history: None,
            state: State::Active,
            selected: None,
            history_results: Vec::new(),
            active_results: Vec::new(),
            rows: screen.pages.rows(),
            cols: screen.pages.cols(),
        };
        result.reload_active(screen);
        result
    }

    /// End the search and release its pins. If the screen is already gone, just drop the search.
    /// Port of `ScreenSearch.deinit`.
    pub fn deinit(mut self, screen: &mut Screen) {
        if self.belongs_to(screen) {
            self.release_pins(&mut screen.pages);
        }
    }

    fn release_pins(&mut self, pages: &mut PageList) {
        self.drop_history(pages);
        self.deselect(pages);
    }

    /// True if the search was made for `screen`, so that its pins are safe to follow.
    pub(super) fn belongs_to(&self, screen: &Screen) -> bool {
        self.list_id == screen.pages.id()
    }

    pub(super) fn state(&self) -> State {
        self.state
    }

    /// The text searched for.
    pub fn needle(&self) -> &[u8] {
        self.active.needle()
    }

    /// The number of matches so far. Port of `ScreenSearch.matchesLen`.
    pub fn matches_len(&self) -> usize {
        self.active_results.len() + self.history_results.len()
    }

    /// Every match so far, newest first. Port of `ScreenSearch.matches`.
    pub fn matches(&self) -> impl Iterator<Item = &Flattened> {
        self.active_results
            .iter()
            .rev()
            .chain(&self.history_results)
    }

    /// The match at `index`, counting from the newest. Port of `ScreenSearch.matchAt`.
    pub fn match_at(&self, index: usize) -> Option<&Flattened> {
        match index.checked_sub(self.active_results.len()) {
            None => self.active_results.iter().rev().nth(index),
            Some(index) => self.history_results.get(index),
        }
    }

    /// The selected match. Port of `ScreenSearch.selectedMatch`.
    pub fn selected_match(&self) -> Option<&Flattened> {
        self.match_at(self.selected_index()?)
    }

    /// The index of the selected match, counting from the newest.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected.as_ref().map(|m| m.index)
    }

    /// Start over if the screen was resized, since a reflow replaces every page. Returns true if it
    /// did, with the active area loaded again. Port of `ScreenSearch.resetIfDimensionsChanged`.
    ///
    /// This must come before anything that looks at the results.
    fn reset_if_changed(&mut self, screen: &mut Screen) -> bool {
        let owned = self.belongs_to(screen);
        if owned && self.rows == screen.pages.rows() && self.cols == screen.pages.cols() {
            return false;
        }
        if owned {
            self.release_pins(&mut screen.pages);
        }
        *self = ScreenSearch::new(screen, self.needle());
        true
    }

    /// Search everything now. Port of `ScreenSearch.searchAll`.
    pub fn search_all(&mut self, screen: &mut Screen) {
        loop {
            match self.tick() {
                TickResult::Progress => {}
                TickResult::FeedRequired => self.feed(screen),
                TickResult::Complete => return,
            }
        }
    }

    /// Search the text loaded so far, without reading the screen. Port of `ScreenSearch.tick`.
    pub fn tick(&mut self) -> TickResult {
        match self.state {
            State::Active => self.tick_active(),
            State::History => self.tick_history(),
            State::HistoryFeed => return TickResult::FeedRequired,
            State::Complete => return TickResult::Complete,
        }
        TickResult::Progress
    }

    /// Load more history, and drop results that are gone once there is no more. Port of
    /// `ScreenSearch.feed`.
    pub fn feed(&mut self, screen: &mut Screen) {
        self.reset_if_changed(screen);
        let Some(history) = &mut self.history else {
            self.state = State::Complete;
            return;
        };
        if !history.searcher.feed(&screen.pages) {
            self.state = State::Complete;
            self.prune_history(&mut screen.pages);
            return;
        }
        if self.state.needs_feed() {
            self.state = State::History;
        }
    }

    fn tick_active(&mut self) {
        while let Some(hl) = self.active.next() {
            self.active_results.push(hl);
        }
        self.state = State::History;
    }

    fn tick_history(&mut self) {
        let Some(history) = &mut self.history else {
            self.state = State::Complete;
            return;
        };
        while let Some(hl) = history.searcher.next() {
            if !hl.ends_on(&[history.origin]) {
                self.history_results.push(hl);
            }
        }
        self.state = State::HistoryFeed;
    }

    /// Drop the history results whose page changed or is gone. Port of
    /// `ScreenSearch.pruneHistory`.
    fn prune_history(&mut self, pages: &mut PageList) {
        if self.history_results.is_empty() {
            return;
        }
        let live = live_pages(pages);
        let active_len = self.active_results.len();
        let selected = self.selected_index();
        let mut index = active_len;
        let mut removed_before = 0;
        let mut removed_selected = false;
        self.history_results.retain(|hl| {
            let keep = is_live(hl, |node| live.get(&node).copied());
            if !keep {
                removed_before += usize::from(selected.is_some_and(|s| index < s));
                removed_selected |= selected == Some(index);
            }
            index += 1;
            keep
        });
        if removed_selected {
            self.deselect(pages);
        } else if let Some(m) = &mut self.selected {
            m.index -= removed_before;
        }
    }

    /// Deselect a history match whose page changed or is gone. Port of
    /// `ScreenSearch.validateSelectedHistory`.
    fn validate_selected_history(&mut self, pages: &mut PageList) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(index) = index.checked_sub(self.active_results.len()) else {
            return;
        };
        let valid = self
            .history_results
            .get(index)
            .is_some_and(|hl| is_live(hl, |node| serial_of(pages, node)));
        if !valid {
            self.deselect(pages);
        }
    }

    fn deselect(&mut self, pages: &mut PageList) {
        if let Some(m) = self.selected.take() {
            // SAFETY: `belongs_to` was checked, so these pins are tracked by `pages`.
            unsafe { m.highlight.deinit(pages) };
        }
    }

    fn drop_history(&mut self, pages: &mut PageList) {
        if let Some(h) = self.history.take() {
            h.searcher.deinit(pages);
            pages.untrack_pin(h.start_pin);
        }
        self.history_results.clear();
    }

    /// Search the active area again because it changed, and the pages that moved from it into the
    /// history. Port of `ScreenSearch.reloadActive`.
    pub fn reload_active(&mut self, screen: &mut Screen) {
        if self.reset_if_changed(screen) {
            return;
        }
        let no_scrollback = screen.no_scrollback;
        let pages = &mut screen.pages;
        self.validate_selected_history(pages);

        // The selected match scrolled out of the history. Select the oldest one at the end.
        // SAFETY: `reset_if_changed` made sure that `pages` owns the search's pins.
        let select_oldest = self
            .selected
            .as_ref()
            .is_some_and(|m| unsafe { (*m.highlight.start).garbage || (*m.highlight.end).garbage });
        if select_oldest {
            self.deselect(pages);
        }

        match self.active.update(pages) {
            Some(node) => {
                if !no_scrollback {
                    self.extend_history(pages, node);
                }
            }
            // Only an empty needle has no overlap with the history, and it never has results.
            None => self.drop_history(pages),
        }

        // Search the active area again, without losing our place in the history.
        let old_active_len = self.active_results.len();
        let old_index = self.selected_index();
        self.active_results.clear();
        let old_state = self.state;
        self.tick_active();
        if old_state != State::Active {
            self.state = old_state;
        }

        // The search works by page, so it also finds rows above the active area. Those count as
        // history, unless there is none.
        if no_scrollback {
            let top = pages.get_top_left(Tag::Active);
            // SAFETY: the active search just read these results from live pages.
            let first = self
                .active_results
                .iter()
                .position(|hl| unsafe { top.before(hl.end_pin()) })
                .unwrap_or(self.active_results.len());
            self.active_results.drain(..first);
        }

        // Point the selection at the same match again.
        if let (Some(old_index), Some(m)) = (old_index, &mut self.selected) {
            let new_len = self.active_results.len();
            if old_index >= old_active_len {
                m.index = m.index - old_active_len + new_len;
            } else {
                // SAFETY: `pages` owns the pins.
                let (start, end) = unsafe { (*m.highlight.start, *m.highlight.end) };
                let same = |hl: &Flattened| {
                    let Untracked { start: s, end: e } = hl.untracked();
                    s.eql(start) && e.eql(end)
                };
                match self.active_results.iter().position(same) {
                    Some(i) => m.index = new_len - 1 - i,
                    None => {
                        self.deselect(pages);
                        self.reselect(screen, Select::Next);
                    }
                }
            }
        }

        if select_oldest {
            self.reselect(screen, Select::Prev);
        }
    }

    /// Search the pages that moved from the active area into the history. `first_active` is the
    /// oldest page the active search covers. Part of `ScreenSearch.reloadActive`.
    fn extend_history(&mut self, pages: &mut PageList, first_active: *mut Node) {
        // SAFETY (this function): `pages` owns the start pin, and `first_active` is live.
        if let Some(h) = &self.history
            && unsafe { (*h.start_pin).garbage }
        {
            // Every page up to the start was pruned.
            self.drop_history(pages);
        }
        let Some(history) = &mut self.history else {
            self.history = Some(HistorySearch {
                searcher: PageListSearch::init(self.active.needle(), pages, first_active),
                start_pin: pages.track_pin(Pin::at(first_active)),
                origin: (first_active, unsafe { (*first_active).serial }),
            });
            return;
        };

        let start_pin = unsafe { &mut *history.start_pin };
        if start_pin.node == first_active {
            return;
        }
        // The active search had the matches that cross onto the first of these pages from above, and
        // still has the ones that cross onto the page it now starts with.
        let mut window = SlidingWindow::init(Direction::Forward, self.active.needle());
        let above = unsafe { wrapped_pages_above(start_pin.node, self.active.needle().len()) };
        for node in above.into_iter().rev() {
            window.append(node);
        }
        let mut not_ours: Vec<_> = window.pages().collect();
        not_ours.push((first_active, unsafe { (*first_active).serial }));
        loop {
            window.append(start_pin.node);
            if start_pin.node == first_active {
                break;
            }
            let next = unsafe { (*start_pin.node).next };
            if next.is_null() {
                break;
            }
            // The new page can be shorter, so don't keep the old position.
            *start_pin = Pin::at(next);
        }
        debug_assert!(start_pin.node == first_active);

        let mut results = Vec::new();
        while let Some(hl) = window.next() {
            if !hl.ends_on(&not_ours) {
                results.push(hl);
            }
        }
        if let Some(m) = &mut self.selected
            && m.index >= self.active_results.len()
        {
            m.index += results.len();
        }
        self.history_results.splice(0..0, results.into_iter().rev());
    }

    /// Select another match, and return true if there is one. Port of `ScreenSearch.select`.
    pub fn select(&mut self, screen: &mut Screen, to: Select) -> bool {
        self.reload_active(screen);
        self.reselect(screen, to)
    }

    /// Select another match from the current results.
    fn reselect(&mut self, screen: &mut Screen, to: Select) -> bool {
        let pages = &mut screen.pages;
        // Only results on live pages can be tracked.
        self.prune_history(pages);
        let Some(last) = self.matches_len().checked_sub(1) else {
            self.deselect(pages);
            return false;
        };
        let index = match (self.selected_index(), to) {
            (None, Select::Next) => 0,
            (None, Select::Prev) => last,
            (Some(i), Select::Next) if i >= last => 0,
            (Some(i), Select::Next) => i + 1,
            (Some(0), Select::Prev) => last,
            (Some(i), Select::Prev) => i - 1,
        };
        let Some(hl) = self.match_at(index) else {
            return false;
        };
        let highlight = hl.untracked().track(pages);
        self.deselect(pages);
        self.selected = Some(SelectedMatch { index, highlight });
        true
    }
}

/// The generation of every page in the list.
fn live_pages(pages: &PageList) -> HashMap<*mut Node, u64> {
    let mut result = HashMap::new();
    let mut node = pages.first_node();
    while !node.is_null() {
        // SAFETY: the list's nodes are live.
        unsafe {
            result.insert(node, (*node).serial);
            node = (*node).next;
        }
    }
    result
}

/// The generation of `target`, if it is still in the list. Never follows `target` itself.
fn serial_of(pages: &PageList, target: *mut Node) -> Option<u64> {
    let mut node = pages.first_node();
    while !node.is_null() {
        // SAFETY: the list's nodes are live.
        unsafe {
            if node == target {
                return Some((*node).serial);
            }
            node = (*node).next;
        }
    }
    None
}

/// True if every page of a result is still what it was. Port of
/// `ScreenSearch.historyResultIsValid`.
fn is_live(hl: &Flattened, serial: impl Fn(*mut Node) -> Option<u64>) -> bool {
    hl.chunks
        .iter()
        .all(|chunk| serial(chunk.node) == Some(chunk.serial))
}

#[cfg(test)]
mod tests;
