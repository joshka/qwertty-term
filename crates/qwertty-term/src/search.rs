//! Searching a pane's scrollback.
//!
//! [`PaneSearch`] is the search itself. It lives in the [`Engine`](crate::engine::Engine), next to
//! the terminal that it reads, and runs in steps that each have a time limit, so that a search of a
//! long scrollback doesn't block the main thread. It follows the terminal while output arrives.
//!
//! [`SearchState`] is what the search bar shows: the needle, how many matches there are and which
//! one is the current one. It has no AppKit in it, so it can be tested without a window.

use std::time::{Duration, Instant};

use qwertty_term_vt::highlight::{Flattened, Untracked};
use qwertty_term_vt::pagelist::PageList;
use qwertty_term_vt::point::Tag;
use qwertty_term_vt::search::terminal::{Results, SelectScroll, Status};
use qwertty_term_vt::search::{ScreenSearch, Select, TerminalSearch};
use qwertty_term_vt::terminal::Terminal;

use crate::selection::ScreenRange;

/// How long one step of a search may take. A step can go over it by the time that one page takes,
/// which is well below a millisecond.
pub const STEP: Duration = Duration::from_millis(4);

/// How far a search is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// How many matches there are so far.
    pub count: usize,
    /// The current match, counting from the top.
    pub current: Option<usize>,
    /// Whether there is more to search.
    pub running: bool,
}

/// A search of one terminal. Matches count from the top, although it finds the newest ones first.
pub struct PaneSearch {
    search: TerminalSearch,
    /// The revision of the terminal that the search last read.
    revision: Option<u64>,
}

impl PaneSearch {
    pub fn new(needle: &[u8]) -> PaneSearch {
        PaneSearch {
            search: TerminalSearch::new(needle),
            revision: None,
        }
    }

    /// Take in what changed in the terminal, so that all matches name text that still exists.
    fn update(&mut self, terminal: &mut Terminal, revision: u64) {
        if self.revision != Some(revision) {
            self.search.feed(terminal, true);
            // Feeding a complete search drops the matches whose text is gone.
            if self.search.status() != Status::Complete {
                self.search.refresh(terminal, Results::Matches);
            }
            self.revision = Some(revision);
        }
    }

    /// Search on for up to `limit`. Returns how far it is.
    pub fn step(&mut self, terminal: &mut Terminal, revision: u64, limit: Duration) -> Progress {
        let start = Instant::now();
        self.update(terminal, revision);
        loop {
            match self.search.status() {
                Status::Complete => break,
                Status::Running => {
                    self.search.tick();
                }
                Status::FeedRequired => self.search.feed(terminal, false),
            }
            if start.elapsed() >= limit {
                break;
            }
        }
        self.progress()
    }

    pub fn progress(&self) -> Progress {
        let Some(screen) = self.search.active_screen_search() else {
            return Progress::default();
        };
        let count = screen.matches_len();
        Progress {
            count,
            current: screen.selected_index().map(|newest| count - 1 - newest),
            running: self.search.status() != Status::Complete,
        }
    }

    /// Go to the next match below the current one, or above it. Wraps around at the ends, and
    /// starts at the top or the bottom. Returns where it is.
    pub fn select(
        &mut self,
        terminal: &mut Terminal,
        revision: u64,
        forward: bool,
    ) -> Option<ScreenRange> {
        self.update(terminal, revision);
        // The search counts from the newest match, so its next one is the one above.
        let to = if forward { Select::Prev } else { Select::Next };
        if !self.search.select(terminal, to, SelectScroll::Never) {
            return None;
        }
        let selected = self.search.active_screen_search()?.selected_match()?;
        range(terminal.screen().pages(), selected)
    }

    /// The matches in `rows` rows from the absolute row `top`, and which one of them is the current
    /// one.
    ///
    /// There can be hundreds of thousands of matches, so this doesn't go through all of them.
    pub fn visible(
        &mut self,
        terminal: &mut Terminal,
        revision: u64,
        top: usize,
        rows: usize,
    ) -> (Vec<ScreenRange>, Option<usize>) {
        self.update(terminal, revision);
        let Some(screen) = self.search.active_screen_search() else {
            return (Vec::new(), None);
        };
        let pages = terminal.screen().pages();
        let count = screen.matches_len();
        let at = |index: usize| range_at(pages, screen, count - 1 - index);

        // The first match that ends in or below the rows.
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = low + (high - low) / 2;
            if at(middle).is_some_and(|m| m.bottom_right.1 < top) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let matches: Vec<_> = (low..count)
            .map_while(at)
            .take_while(|m| m.top_left.1 < top + rows)
            .collect();
        let current = self.progress().current;
        let current = current
            .and_then(|index| index.checked_sub(low))
            .filter(|index| *index < matches.len());
        (matches, current)
    }
}

/// Where the match is that has `index`, counting from the newest.
fn range_at(pages: &PageList, screen: &ScreenSearch, index: usize) -> Option<ScreenRange> {
    range(pages, screen.match_at(index)?)
}

fn range(pages: &PageList, found: &Flattened) -> Option<ScreenRange> {
    let Untracked { start, end } = found.untracked();
    let place = |pin| {
        let at = pages.point_from_pin(Tag::Screen, pin)?.coord();
        Some((at.x as usize, at.y as usize))
    };
    Some(ScreenRange {
        top_left: place(start)?,
        bottom_right: place(end)?,
        rectangle: false,
    })
}

/// What a pane's search bar shows.
#[derive(Debug, Clone, Default)]
pub struct SearchState {
    /// Whether the search bar is open.
    active: bool,
    /// What the user has typed.
    needle: String,
    progress: Progress,
    /// Whether to go to the first match once the search knows it.
    go_to_first: bool,
}

impl SearchState {
    /// Open the search bar. Opening it again keeps the search.
    pub fn open(&mut self) {
        self.active = true;
    }

    /// Close the search bar and forget the search.
    pub fn close(&mut self) {
        *self = SearchState::default();
    }

    /// Whether the search bar is open.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Whether there is anything to search for.
    pub fn is_searching(&self) -> bool {
        self.active && !self.needle.is_empty()
    }

    /// What the user has typed.
    pub fn needle(&self) -> &str {
        &self.needle
    }

    /// Start over with another needle.
    pub fn start(&mut self, needle: &str) {
        self.needle = needle.to_string();
        self.progress = Progress::default();
        self.go_to_first = !needle.is_empty();
    }

    /// Take over how far the search is. Returns whether to go to the first match now. The first
    /// match is found last, so that has to wait for the end of the search.
    pub fn set_progress(&mut self, progress: Progress) -> bool {
        self.progress = progress;
        if progress.current.is_some() {
            // The user was faster.
            self.go_to_first = false;
        }
        !progress.running && std::mem::take(&mut self.go_to_first) && progress.count > 0
    }

    /// Which match is the current one, counting from the top.
    pub fn current_index(&self) -> Option<usize> {
        self.progress.current
    }

    /// How many matches there are.
    pub fn count(&self) -> usize {
        self.progress.count
    }

    /// The counter in the search bar: `3/17`, or `-/17` if none of them is the current one. Empty
    /// without a needle.
    pub fn counter_label(&self) -> String {
        let Progress { count, current, .. } = self.progress;
        match current {
            _ if self.needle.is_empty() => String::new(),
            Some(index) => format!("{}/{count}", index + 1),
            None if count == 0 && !self.progress.running => "0/0".to_string(),
            None => format!("-/{count}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(count: usize, current: Option<usize>, running: bool) -> Progress {
        Progress {
            count,
            current,
            running,
        }
    }

    #[test]
    fn closing_forgets_the_search() {
        let mut state = SearchState::default();
        assert!(!state.is_active());
        state.open();
        assert!(state.is_active() && !state.is_searching());
        state.start("foo");
        assert!(state.is_searching());
        state.set_progress(progress(1, Some(0), false));
        state.close();
        assert!(!state.is_active());
        assert_eq!((state.needle(), state.count()), ("", 0));
        assert_eq!(state.current_index(), None);
    }

    #[test]
    fn the_counter_shows_how_far_the_search_is() {
        let mut state = SearchState::default();
        assert_eq!(state.counter_label(), "");
        state.start("x");
        for (progress, label) in [
            (progress(0, None, true), "-/0"),
            (progress(7, None, true), "-/7"),
            (progress(9, Some(2), false), "3/9"),
            (progress(9, None, false), "-/9"),
            (progress(0, None, false), "0/0"),
        ] {
            state.set_progress(progress);
            assert_eq!(state.counter_label(), label);
        }
    }

    #[test]
    fn goes_to_the_first_match_once_and_at_the_end() {
        let mut state = SearchState::default();
        state.start("x");
        assert!(!state.set_progress(progress(3, None, true)));
        assert!(state.set_progress(progress(5, None, false)));
        // More output is no reason to go back to it.
        assert!(!state.set_progress(progress(6, None, false)));

        // Nor is a search in which the user already went to a match, or one without any.
        state.start("x");
        assert!(!state.set_progress(progress(3, Some(1), true)));
        assert!(!state.set_progress(progress(5, Some(3), false)));
        state.start("x");
        assert!(!state.set_progress(progress(0, None, false)));
        assert!(!state.set_progress(progress(1, None, false)));
    }
}
