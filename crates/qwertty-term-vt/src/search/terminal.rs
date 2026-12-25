//! [`TerminalSearch`] — search a whole terminal. Port of `src/terminal/search/terminal.zig`
//! (Ghostty 1.1.0).

use crate::highlight::Flattened;
use crate::pagelist::Direction;
use crate::point::{Point, Tag};
use crate::screen::Scroll;
use crate::terminal::{ScreenKey, ScreenSet, Terminal};

use super::screen::{State, TickResult};
use super::{ScreenSearch, Select, ViewportSearch};

const KEYS: [ScreenKey; 2] = [ScreenKey::Primary, ScreenKey::Alternate];

/// Searches every screen of a terminal, plus the viewport of the active one. Port of
/// `TerminalSearch`.
///
/// Results survive switching between the primary and alternate screens, resizing, resetting and
/// pruned scrollback. Call [`run`](Self::run) after the terminal changes. To search in steps
/// instead, call [`feed`](Self::feed) after a change and whenever [`status`](Self::status) asks for
/// it, and [`tick`](Self::tick) while the search is running.
///
/// Every method that takes a [`Terminal`] must get the same one.
///
/// ```
/// use qwertty_term_vt::search::TerminalSearch;
/// use qwertty_term_vt::stream::{Stream, TerminalHandler};
/// use qwertty_term_vt::terminal::{Options, Terminal};
///
/// let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
/// let mut stream = Stream::new(TerminalHandler::new(terminal));
/// stream.feed(b"error: one\r\nok\r\nError: two\r\n");
/// let mut search = TerminalSearch::new(b"error");
/// search.run(stream.terminal_mut());
/// assert_eq!(search.active_screen_search().unwrap().matches_len(), 2);
/// ```
pub struct TerminalSearch {
    viewport: ViewportSearch,
    /// Indexed by [`ScreenKey`].
    screens: [Option<Entry>; 2],
    /// The active screen as of the last feed.
    active_key: ScreenKey,
    /// `None` after a feed that changed the viewport, until someone asks for the matches.
    viewport_matches: Option<Vec<Flattened>>,
}

struct Entry {
    search: ScreenSearch,
    /// The generation of the screen. A new screen can reuse the address of a removed one.
    generation: usize,
}

/// The state of a search. Port of `TerminalSearch.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// [`TerminalSearch::tick`] can make progress.
    Running,
    /// The search needs a feed, which is also how it starts out.
    FeedRequired,
    /// Everything as of the last feed was searched.
    Complete,
}

/// What a tick did. Port of `TerminalSearch.Tick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Complete,
    /// At least one screen made progress.
    Progress,
    /// Every unfinished search needs a feed.
    Blocked,
}

/// Whether selecting a match scrolls to it. Port of `TerminalSearch.SelectScroll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectScroll {
    /// Scroll if the match isn't visible yet.
    #[default]
    IfNeeded,
    Never,
}

/// Results of a [`TerminalSearch`], for [`TerminalSearch::refresh`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Results {
    /// The selected match.
    Selected,
    /// Every match on the active screen.
    Matches,
    /// [`TerminalSearch::viewport_matches`].
    Viewport,
}

impl TerminalSearch {
    /// A search for `needle`, ignoring ASCII case. The first feed reads the terminal. Port of
    /// `TerminalSearch.init`.
    pub fn new(needle: &[u8]) -> TerminalSearch {
        let mut viewport = ViewportSearch::init(needle);
        viewport.active_dirty = Some(true);
        TerminalSearch {
            viewport,
            screens: [None, None],
            active_key: ScreenKey::Primary,
            viewport_matches: None,
        }
    }

    /// The text searched for.
    pub fn needle(&self) -> &[u8] {
        self.viewport.needle()
    }

    /// The search of the screen that was active at the last feed, or `None` before the first one.
    /// Port of `TerminalSearch.activeScreenSearch`.
    pub fn active_screen_search(&self) -> Option<&ScreenSearch> {
        self.screens[self.active_key as usize]
            .as_ref()
            .map(|e| &e.search)
    }

    /// Port of `TerminalSearch.status`.
    pub fn status(&self) -> Status {
        let mut result = None;
        for entry in self.screens.iter().flatten() {
            match entry.search.state() {
                State::Active | State::History => return Status::Running,
                State::HistoryFeed => result = Some(Status::FeedRequired),
                State::Complete => result = result.or(Some(Status::Complete)),
            }
        }
        // A search that was never fed hasn't seen the terminal.
        result.unwrap_or(Status::FeedRequired)
    }

    /// Bring the search up to date with the terminal, however long that takes.
    ///
    /// Everything that changed since the last call is searched again. Not upstream.
    pub fn run(&mut self, t: &mut Terminal) {
        self.feed(t, true);
        loop {
            match self.tick() {
                Tick::Progress => {}
                Tick::Blocked => self.feed(t, false),
                Tick::Complete => return,
            }
        }
    }

    /// Search the text loaded so far, without reading the terminal. Port of `TerminalSearch.tick`.
    pub fn tick(&mut self) -> Tick {
        let mut result = Tick::Complete;
        for entry in self.screens.iter_mut().flatten() {
            match entry.search.tick() {
                TickResult::Progress => result = Tick::Progress,
                TickResult::FeedRequired if result == Tick::Complete => result = Tick::Blocked,
                TickResult::FeedRequired | TickResult::Complete => {}
            }
        }
        result
    }

    /// Read what the search needs from the terminal, and notice what changed in it. Port of
    /// `TerminalSearch.feed`.
    ///
    /// Keep feeding a complete search, since this is how it learns about changes. `active_dirty`
    /// says that the active area may have changed since the last feed. When in doubt, pass true.
    ///
    /// As upstream, [`viewport_matches`](Self::viewport_matches) can miss text that was written in
    /// the active area and then scrolled out of it between two feeds, while the viewport stayed
    /// where it was. Feeding after every write avoids that.
    pub fn feed(&mut self, t: &mut Terminal, active_dirty: bool) {
        self.active_key = t.screens.active_key();

        for key in KEYS {
            let entry = &mut self.screens[key as usize];
            if entry.as_ref().is_some_and(|e| !e.is_valid(&t.screens, key)) {
                *entry = None;
            }
            let generation = t.screens.generation(key);
            if entry.is_none()
                && let Some(screen) = t.screens.get_mut(key)
            {
                let search = ScreenSearch::new(screen, self.viewport.needle());
                *entry = Some(Entry { search, generation });
            }
        }

        if active_dirty {
            self.viewport.active_dirty = Some(true);
            if let Some(entry) = &mut self.screens[self.active_key as usize] {
                entry.search.reload_active(t.screen_mut());
            }
        }
        if self.viewport.update(&t.screen().pages) {
            self.viewport_matches = None;
        }

        for (key, entry) in KEYS.into_iter().zip(&mut self.screens) {
            if let Some(entry) = entry
                && entry.search.state().needs_feed()
                && let Some(screen) = t.screens.get_mut(key)
            {
                entry.search.feed(screen);
            }
        }
    }

    /// The matches on the pages that the viewport covers, as of the last feed. This can include
    /// some just outside the viewport. Port of `TerminalSearch.viewportMatches`.
    pub fn viewport_matches(&mut self) -> &[Flattened] {
        // The viewport search only returns each match once.
        self.viewport_matches
            .get_or_insert_with(|| std::iter::from_fn(|| self.viewport.next()).collect())
    }

    /// Make sure that every page these results name still exists, so that they can be followed into
    /// the terminal. Not upstream.
    ///
    /// Results are as of the last feed, and changing the terminal can free their pages. This feeds
    /// the search if that happened, and does nothing otherwise.
    pub fn refresh(&mut self, t: &mut Terminal, results: Results) {
        if self.is_live(t, results) {
            return;
        }
        self.feed(t, true);
        if !self.is_live(t, results) {
            // Nothing is known to get here. Starting over is always safe.
            *self = TerminalSearch::new(self.needle());
            self.feed(t, true);
        }
    }

    fn is_live(&mut self, t: &Terminal, results: Results) -> bool {
        let key = self.active_key;
        if results == Results::Viewport {
            self.viewport_matches();
        }
        let Some(entry) = &self.screens[key as usize] else {
            // Never fed, so there are no results.
            return true;
        };
        let Some(screen) = t
            .screens
            .get(key)
            .filter(|_| entry.is_valid(&t.screens, key))
        else {
            return false;
        };
        let pages = &screen.pages;
        match results {
            Results::Selected => Flattened::all_live(pages, entry.search.selected_match()),
            Results::Matches => Flattened::all_live(pages, entry.search.matches()),
            Results::Viewport => Flattened::all_live(pages, self.viewport_matches.iter().flatten()),
        }
    }

    /// Select another match on the active screen, and return true if there is one. Port of
    /// `TerminalSearch.select`.
    pub fn select(&mut self, t: &mut Terminal, to: Select, scroll: SelectScroll) -> bool {
        // Screens can come and go between feeds.
        self.feed(t, false);
        let Some(entry) = &mut self.screens[self.active_key as usize] else {
            return false;
        };
        let screen = t.screen_mut();
        entry.search.select(screen, to);
        let Some(hl) = entry.search.selected_match() else {
            return false;
        };
        if scroll == SelectScroll::Never {
            return true;
        }

        let viewport = Point::new(Tag::Viewport, Default::default());
        let mut chunks = screen
            .pages
            .page_iterator(Direction::RightDown, viewport, None);
        // SAFETY: nothing changes the page list while iterating.
        while let Some(chunk) = unsafe { chunks.next() } {
            let visible = hl
                .chunks
                .iter()
                .any(|h| h.node == chunk.node && h.start < chunk.end && chunk.start < h.end);
            if visible {
                return true;
            }
        }
        screen.scroll(Scroll::Pin(hl.start_pin()));
        true
    }
}

impl Entry {
    /// True if the search is for the current screen of this key.
    fn is_valid(&self, screens: &ScreenSet, key: ScreenKey) -> bool {
        self.generation == screens.generation(key)
            && screens.get(key).is_some_and(|s| self.search.belongs_to(s))
    }
}

#[cfg(test)]
mod tests;
