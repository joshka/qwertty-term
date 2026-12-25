//! Ports of the `terminal.zig` search tests.

use super::*;
use crate::page::size::CellCountInt;
use crate::stream::{Stream, TerminalHandler};
use crate::terminal::Options;

struct Term(Stream<TerminalHandler>);

impl Term {
    fn new(rows: CellCountInt) -> Term {
        Term(Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols: 10,
                rows,
                max_scrollback_bytes: Some(usize::MAX),
                ..Default::default()
            })
            .unwrap(),
        )))
    }

    fn feed(&mut self, bytes: &str) {
        self.0.feed(bytes.as_bytes());
    }

    fn t(&mut self) -> &mut Terminal {
        &mut self.0.handler.terminal
    }

    /// Run the search until it is complete.
    fn run(&mut self, search: &mut TerminalSearch) {
        loop {
            match search.status() {
                Status::FeedRequired => search.feed(self.t(), true),
                Status::Running => drop(search.tick()),
                Status::Complete => return,
            }
        }
    }

    /// The viewport row of the selected match, if it is in the viewport.
    fn visible_row(&mut self, search: &TerminalSearch) -> Option<u32> {
        let pin = selected(search).start_pin();
        let pages = &self.t().screen().pages;
        let y = pages.point_from_pin(Tag::Viewport, pin)?.coord().y;
        (y < u32::from(pages.rows())).then_some(y)
    }
}

fn selected(search: &TerminalSearch) -> &Flattened {
    let screen = search.active_screen_search().unwrap();
    screen.selected_match().unwrap()
}

// "starts feed required and runs to complete"
#[test]
fn starts_feed_required_and_runs_to_complete() {
    let mut t = Term::new(2);
    t.feed("Fizz\r\nBuzz\r\nFizz\r\nBang");
    let mut search = TerminalSearch::new(b"Fizz");
    assert_eq!(search.status(), Status::FeedRequired);
    t.run(&mut search);
    assert_eq!(search.active_screen_search().unwrap().matches_len(), 2);
    assert_eq!(search.tick(), Tick::Complete);
}

// "viewport matches are cached until the next feed"
#[test]
fn viewport_matches_are_cached_until_the_next_feed() {
    let mut t = Term::new(10);
    t.feed("Fizz\r\nBuzz\r\nFizz\r\nBang");
    let mut search = TerminalSearch::new(b"Fizz");
    search.feed(t.t(), true);
    assert_eq!(search.viewport_matches().len(), 2);
    assert_eq!(search.viewport_matches().len(), 2);
    t.feed("\r\nFizz");
    search.feed(t.t(), true);
    assert_eq!(search.viewport_matches().len(), 3);
}

// "select after active screen removal"
#[test]
fn select_after_active_screen_removal() {
    let mut t = Term::new(2);
    t.feed("\x1b[?1049h");
    let mut search = TerminalSearch::new(b"needle");
    search.feed(t.t(), false);
    assert_eq!(search.active_key, ScreenKey::Alternate);
    assert!(search.screens[1].is_some());

    t.feed("\x1b[?1049l");
    t.t().screens.remove(ScreenKey::Alternate);
    search.select(t.t(), Select::Next, SelectScroll::IfNeeded);
    assert_eq!(search.active_key, ScreenKey::Primary);
    assert!(search.screens[1].is_none());
}

// "select scrolls the viewport only when needed"
#[test]
fn select_scrolls_the_viewport_only_when_needed() {
    let mut t = Term::new(2);
    t.feed("Fizz\r\n");
    t.feed(&"\r\n".repeat(30));
    t.feed("Fizz");
    let mut search = TerminalSearch::new(b"Fizz");
    t.run(&mut search);

    // The newest match is already visible.
    assert!(search.select(t.t(), Select::Next, SelectScroll::IfNeeded));
    assert_eq!(t.visible_row(&search), Some(1));
    let scrollbar = t.t().screen_mut().pages.scrollbar();
    assert_eq!(scrollbar.offset, 30);

    // The next one is in the scrollback.
    assert!(search.select(t.t(), Select::Next, SelectScroll::IfNeeded));
    assert_eq!(t.visible_row(&search), Some(0));

    // Back to the newest, without scrolling.
    assert!(search.select(t.t(), Select::Next, SelectScroll::Never));
    assert_eq!(t.visible_row(&search), None);
}

// "deinit after the terminal is gone"
#[test]
fn drop_after_the_terminal_is_gone() {
    let mut t = Term::new(2);
    t.feed("Fizz\r\nBuzz\r\nFizz");
    let mut search = TerminalSearch::new(b"Fizz");
    t.run(&mut search);
    assert!(search.select(t.t(), Select::Next, SelectScroll::Never));
    drop(t);
    // Reading results needs no terminal, and neither does dropping the search.
    assert_eq!(search.tick(), Tick::Complete);
    assert_eq!(search.active_screen_search().unwrap().matches_len(), 2);
    drop(search);
}

// "no matches selects nothing"
#[test]
fn no_matches_selects_nothing() {
    let mut t = Term::new(2);
    let mut search = TerminalSearch::new(b"Fizz");
    search.feed(t.t(), true);
    assert!(!search.select(t.t(), Select::Next, SelectScroll::IfNeeded));
    assert!(!search.select(t.t(), Select::Prev, SelectScroll::IfNeeded));
}

/// Port of `deinit`: dropping the search releases every pin on both screens.
#[test]
fn drop_releases_pins() {
    let mut t = Term::new(2);
    t.feed("Fizz\r\n\x1b[?1049hFizz");
    let count = |t: &mut Term| {
        let screens = &t.t().screens;
        [ScreenKey::Primary, ScreenKey::Alternate]
            .map(|key| screens.get(key).unwrap().pages.count_tracked_pins())
    };
    let before = count(&mut t);
    let mut search = TerminalSearch::new(b"Fizz");
    t.run(&mut search);
    assert!(search.select(t.t(), Select::Next, SelectScroll::IfNeeded));
    assert_ne!(count(&mut t), before);
    drop(search);
    assert_eq!(count(&mut t), before);
}

/// Not upstream: `run` catches up with everything that changed.
#[test]
fn run_searches_everything() {
    let mut t = Term::new(2);
    let mut search = TerminalSearch::new(b"Fizz");
    search.run(t.t());
    let len = |search: &TerminalSearch| search.active_screen_search().unwrap().matches_len();
    assert_eq!(len(&search), 0);
    t.feed("Fizz\r\n");
    while t.t().screen().pages.total_pages() < 4 {
        t.feed("\r\n");
    }
    t.feed("Fizz");
    search.run(t.t());
    assert_eq!(search.status(), Status::Complete);
    assert_eq!(len(&search), 2);
}

/// Not upstream, where this overflows with safety checks on: pruning can leave exactly one byte
/// less than the needle.
#[test]
fn two_letters_over_blank_pages() {
    let mut t = Term::new(2);
    while t.t().screen().pages.total_pages() < 3 {
        t.feed("\r\n");
    }
    let mut search = TerminalSearch::new(b"ab");
    t.run(&mut search);
    assert_eq!(search.active_screen_search().unwrap().matches_len(), 0);
}

/// Not upstream: refreshing feeds the search only if the results name pages that are gone.
#[test]
fn refresh_drops_results_on_freed_pages() {
    for results in [Results::Selected, Results::Matches, Results::Viewport] {
        let mut t = Term::new(2);
        t.feed("Fizz\r\n\r\n\r\nFizz");
        let mut search = TerminalSearch::new(b"Fizz");
        t.run(&mut search);
        assert!(search.select(t.t(), Select::Next, SelectScroll::Never));

        t.feed("\r\nFizz");
        search.refresh(t.t(), results);
        assert_eq!(search.active_screen_search().unwrap().matches_len(), 2);

        t.t().full_reset();
        search.refresh(t.t(), results);
        assert_eq!(search.active_screen_search().unwrap().matches_len(), 0);
        assert!(search.viewport_matches().is_empty());
    }
}

#[test]
fn feed_after_complete_discovers_prepended_snapshot_history() {
    let mut t = Term::new(2);
    t.feed("needle");
    let mut search = TerminalSearch::new(b"needle");
    t.run(&mut search);
    for i in 1..=3 {
        assert!(t.t().screen_mut().pages.prepend_history(
            super::super::history_page(b"needle", b"needle", false),
            true
        ));
        search.feed(t.t(), true);
        t.run(&mut search);
        assert_eq!(
            search.active_screen_search().unwrap().matches_len(),
            1 + i * 2
        );
    }
}
