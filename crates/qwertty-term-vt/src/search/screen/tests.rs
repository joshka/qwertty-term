//! Ports of the `screen.zig` tests.
//!
//! The two "reloadActive partial history cleanup" tests have no port: they inject allocation
//! failures, which abort in Rust.

use super::*;
use crate::compress::CompressionMode;
use crate::point::Point;
use crate::stream::{Stream, TerminalHandler};
use crate::terminal::{Options, Terminal};

struct Term(Stream<TerminalHandler>);

impl Term {
    fn new(rows: CellCountInt) -> Term {
        Term::with_scrollback(rows, 10_000)
    }

    fn with_scrollback(rows: CellCountInt, max_scrollback: usize) -> Term {
        Term(Stream::new(TerminalHandler::new(Terminal::new(Options {
            cols: 10,
            rows,
            max_scrollback_bytes: Some(max_scrollback),
            ..Default::default()
        }))))
    }

    /// Two rows and unlimited scrollback.
    fn unlimited() -> Term {
        Term::with_scrollback(2, usize::MAX)
    }

    fn feed(&mut self, bytes: &str) {
        self.0.feed(bytes.as_bytes());
    }

    fn screen(&mut self) -> &mut Screen {
        self.0.handler.terminal.screen_mut()
    }

    fn pages(&mut self) -> &mut PageList {
        &mut self.screen().pages
    }

    /// Write newlines until there are `n` pages.
    fn grow_to_pages(&mut self, n: usize) {
        while self.pages().total_pages() < n {
            self.feed("\r\n");
        }
    }

    fn newlines(&mut self, n: usize) {
        for _ in 0..n {
            self.feed("\r\n");
        }
    }

    /// A search that is already complete.
    fn search(&mut self, needle: &str) -> ScreenSearch {
        let mut search = ScreenSearch::new(self.screen(), needle.as_bytes());
        search.search_all(self.screen());
        search
    }

    /// Where a match is, as `(start x, start y, end x, end y)`.
    fn at(&mut self, tag: Tag, hl: &Flattened) -> (u16, u32, u16, u32) {
        let hl = hl.untracked();
        let point = |pin| {
            self.0
                .handler
                .terminal
                .screen()
                .pages
                .point_from_pin(tag, pin)
                .unwrap()
                .coord()
        };
        let (start, end) = (point(hl.start), point(hl.end));
        (start.x, start.y, end.x, end.y)
    }

    fn matches(&mut self, search: &ScreenSearch) -> Vec<(u16, u32, u16, u32)> {
        search.matches().map(|m| self.at(Tag::Screen, m)).collect()
    }

    /// Select and return where the selected match is on the screen.
    fn select(&mut self, search: &mut ScreenSearch, to: Select) -> Option<(u16, u32, u16, u32)> {
        let found = search.select(self.screen(), to);
        assert_eq!(found, search.selected_match().is_some());
        self.selected(search)
    }

    fn selected(&mut self, search: &ScreenSearch) -> Option<(u16, u32, u16, u32)> {
        search.selected_match().map(|m| self.at(Tag::Screen, m))
    }
}

// "simple search"
#[test]
fn simple_search() {
    let mut t = Term::new(2);
    t.feed("Fizz\r\nBuzz\r\nFizz\r\nBang");
    let search = t.search("Fizz");
    assert_eq!(search.active_results.len(), 2);
    assert_eq!(t.matches(&search), [(0, 2, 3, 2), (0, 0, 3, 0)]);
}

// "simple search with history"
#[test]
fn simple_search_with_history() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    t.grow_to_pages(3);
    t.newlines(2);
    t.feed("hello.");
    let search = t.search("Fizz");
    assert!(search.active_results.is_empty());
    assert_eq!(t.matches(&search), [(0, 0, 3, 0)]);
}

// "reload active with history change"
#[test]
fn reload_active_with_history_change() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    let mut search = t.search("Fizz");
    assert_eq!(search.matches_len(), 1);

    // Move the start of the active area to another page.
    t.grow_to_pages(2);
    t.newlines(2);
    t.feed("2Fizz");
    search.reload_active(t.screen());
    search.search_all(t.screen());
    assert_eq!(search.matches_len(), 2);
    let hl = search.match_at(1).unwrap();
    assert_eq!(t.at(Tag::Screen, hl), (0, 0, 3, 0));
    let hl = search.match_at(0).unwrap();
    assert_eq!(t.at(Tag::Active, hl), (1, 1, 4, 1));

    // A reset makes the pin garbage.
    t.feed("\x1bcWeFizzing");
    search.reload_active(t.screen());
    search.search_all(t.screen());
    assert_eq!(search.matches_len(), 1);
    let hl = search.match_at(0).unwrap();
    assert_eq!(t.at(Tag::Active, hl), (2, 0, 5, 0));
}

// "active change contents"
#[test]
fn active_change_contents() {
    let mut t = Term::new(5);
    t.feed("Fuzz\r\nBuzz\r\nFizz\r\nBang");
    let mut search = t.search("Fizz");
    assert_eq!(search.active_results.len(), 1);
    t.feed("\x1b[2J\x1b[HBang\r\nFizz\r\nHello!");
    search.reload_active(t.screen());
    search.search_all(t.screen());
    assert_eq!(t.matches(&search), [(0, 1, 3, 1)]);
}

// "select next", "select prev" and "select prev then next"
#[test]
fn select_next_and_prev() {
    let (old, new) = (Some((0, 0, 3, 0)), Some((0, 2, 3, 2)));
    for (steps, expected) in [
        ([Select::Next; 3], [new, old, new]),
        ([Select::Prev; 3], [old, new, old]),
        ([Select::Next, Select::Next, Select::Prev], [new, old, new]),
    ] {
        let mut t = Term::new(2);
        t.feed("Fizz\r\nBuzz\r\nFizz\r\nBang");
        let mut search = ScreenSearch::new(t.screen(), b"Fizz");
        assert!(search.selected_match().is_none());
        search.search_all(t.screen());
        assert_eq!(steps.map(|to| t.select(&mut search, to)), expected);
    }
}

// "select after resize resets stale flattened results"
#[test]
fn select_after_resize_resets_stale_results() {
    let mut t = Term::with_scrollback(3, usize::MAX);
    t.feed("Fizz\r\nBuzz");
    let mut search = t.search("Fizz");
    assert!(search.select(t.screen(), Select::Next));
    assert_eq!(search.cols, 10);

    t.0.handler.terminal.resize(5, 3);
    assert_eq!(search.cols, 10);
    assert_eq!(t.select(&mut search, Select::Next), Some((0, 0, 3, 0)));
    assert_eq!(search.cols, 5);
}

// "select in active changes contents completely"
#[test]
fn select_in_active_changes_contents_completely() {
    let mut t = Term::new(5);
    t.feed("Fizz\r\nBuzz\r\nFizz\r\nBang");
    let mut search = t.search("Fizz");
    t.select(&mut search, Select::Next);
    assert_eq!(t.select(&mut search, Select::Next), Some((0, 0, 3, 0)));

    // The match is gone, so select the first one.
    t.feed("\x1b[2J\x1b[HFuzz\r\nFizz\r\nHello!");
    search.reload_active(t.screen());
    assert_eq!(t.selected(&search), Some((0, 1, 3, 1)));

    // The match is back in the same place, so keep it.
    t.feed("\x1b[2J\x1b[HFuzz\r\nFizz\r\nFizz");
    search.reload_active(t.screen());
    assert_eq!(t.selected(&search), Some((0, 1, 3, 1)));
}

// "select into history"
#[test]
fn select_into_history() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    t.grow_to_pages(3);
    t.newlines(2);
    t.feed("hello.");
    let mut search = t.search("Fizz");
    let expected = Some((0, 0, 3, 0));
    assert_eq!(t.select(&mut search, Select::Next), expected);

    // Neither changing the active area nor adding history moves the selection.
    t.feed("\x1b[2J\x1b[Hyo yo");
    search.reload_active(t.screen());
    assert_eq!(t.selected(&search), expected);
    t.feed("\r\nfizz\r\nfizz\r\nfizz");
    search.reload_active(t.screen());
    assert_eq!(t.selected(&search), expected);
}

// "select prev with history"
#[test]
fn select_prev_with_history() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    t.grow_to_pages(3);
    t.newlines(2);
    t.feed("Fizz.");
    let mut search = t.search("Fizz");
    assert_eq!(t.select(&mut search, Select::Prev), Some((0, 0, 3, 0)));
    assert!(search.select(t.screen(), Select::Prev));
    let hl = search.selected_match().unwrap();
    assert_eq!(t.at(Tag::Active, hl), (0, 1, 3, 1));
}

// "select prev wraps when all matches are in history"
#[test]
fn select_prev_wraps_when_all_matches_are_in_history() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    t.grow_to_pages(3);
    t.newlines(2);
    let mut search = t.search("Fizz");
    assert!(search.active_results.is_empty());
    search.select(t.screen(), Select::Next);
    search.select(t.screen(), Select::Prev);
    assert!(search.selected_match().is_some());
}

// "select after all matches disappear drops the selection"
#[test]
fn select_after_all_matches_disappear() {
    let mut t = Term::new(2);
    t.feed("Fizz");
    let mut search = t.search("Fizz");
    assert!(search.select(t.screen(), Select::Next));
    t.feed("\x1b[1;1H    ");
    assert!(!search.select(t.screen(), Select::Prev));
    assert!(search.selected_match().is_none());
    assert_eq!(search.matches_len(), 0);
}

// "select after partial history erase drops a pruned selection"
#[test]
fn select_after_partial_history_erase() {
    let mut t = Term::unlimited();
    t.feed("error\r\n");
    t.grow_to_pages(3);
    // SAFETY: the first page is live.
    let first_rows = unsafe { (*t.pages().first_node()).data.size.rows };
    let mut search = t.search("error");
    assert!(search.active_results.is_empty());
    assert_eq!(search.history_results.len(), 1);
    assert!(search.select(t.screen(), Select::Next));

    let end = Point::history(0, u32::from(first_rows) - 1);
    t.pages().erase_history(Some(end));
    // SAFETY: the pin is still tracked.
    assert!(unsafe { (*search.selected.as_ref().unwrap().highlight.start).garbage });
    assert!(!search.select(t.screen(), Select::Next));
    assert!(search.selected.is_none());
}

/// A terminal with "error" on the last row of its first page, and a complete search for it.
fn match_ending_first_page() -> (Term, ScreenSearch, *mut Node) {
    let mut t = Term::unlimited();
    let first = t.pages().first_node();
    // SAFETY: the first page is live.
    let is_full = |node: *mut Node| unsafe { (*node).data.size.rows == (*node).data.capacity.rows };
    while !is_full(first) {
        t.feed("\r\n");
    }
    t.feed("error");
    t.newlines(3);
    let search = t.search("error");
    assert!(search.active_results.is_empty());
    assert_eq!(search.history_results.len(), 1);
    (t, search, first)
}

/// Erase the first row, which moves the other rows of its page up.
fn erase_first_row(t: &mut Term) {
    t.pages().erase_history(Some(Point::history(0, 0)));
}

fn split_in_half(t: &mut Term, node: *mut Node) {
    // SAFETY: the node is live.
    let y = unsafe { (*node).data.size.rows } / 2;
    t.pages().split(Pin::with(node, y, 0)).unwrap();
}

#[track_caller]
fn assert_nothing_to_select(t: &mut Term, search: &mut ScreenSearch) {
    assert!(!search.select(t.screen(), Select::Next));
    assert!(search.selected.is_none());
    assert!(search.history_results.is_empty());
}

// "select after history compaction ignores replaced results"
#[test]
fn select_after_history_compaction() {
    let mut t = Term::unlimited();
    t.feed("error\r\n");
    let first = t.pages().first_node();
    t.grow_to_pages(3);
    split_in_half(&mut t, first);
    let mut search = t.search("error");
    assert_eq!(search.history_results.len(), 1);
    assert_ne!(t.pages().compact(first), None);
    assert_nothing_to_select(&mut t, &mut search);
}

// "select after partial history page erase ignores shifted results"
#[test]
fn select_after_partial_page_erase() {
    let (mut t, mut search, first) = match_ending_first_page();
    // SAFETY: the first page is live, and erasing one row keeps it.
    let rows = || unsafe { (*first).data.size.rows };
    let before = rows();
    erase_first_row(&mut t);
    assert_eq!(rows(), before - 1);
    assert_nothing_to_select(&mut t, &mut search);
}

// "reload defers pruning unselected history results"
#[test]
fn reload_defers_pruning() {
    let (mut t, mut search, _) = match_ending_first_page();
    erase_first_row(&mut t);
    search.reload_active(t.screen());
    assert_eq!(search.history_results.len(), 1);
    assert_nothing_to_select(&mut t, &mut search);
}

// "reload after partial history page erase drops shifted selection first"
#[test]
fn reload_drops_shifted_selection() {
    let (mut t, mut search, _) = match_ending_first_page();
    assert!(search.select(t.screen(), Select::Next));
    erase_first_row(&mut t);

    // Move the active area onto another page and add matches, so the reload adds history.
    let active_node = |t: &mut Term| t.pages().get_top_left(Tag::Active).node;
    let before = active_node(&mut t);
    while active_node(&mut t) == before {
        t.feed("error\r\n");
    }
    search.reload_active(t.screen());
    assert!(search.selected.is_none());
}

// "select after history page split ignores moved results"
#[test]
fn select_after_page_split() {
    let (mut t, mut search, first) = match_ending_first_page();
    split_in_half(&mut t, first);
    assert_nothing_to_select(&mut t, &mut search);
}

// "screen search no scrollback has no history"
#[test]
fn no_scrollback_has_no_history() {
    let mut t = Term::with_scrollback(2, 0);
    t.feed("\x1b[?1049hFizz\r\n\x1b[22Jhello.");
    let search = t.search("Fizz");
    assert_eq!(search.matches_len(), 0);
}

// "select after clearing scrollback"
#[test]
fn select_after_clearing_scrollback() {
    let mut t = Term::unlimited();
    t.feed("error\r\n");
    while t.pages().total_pages() < 3 {
        t.feed("error\r\n");
    }
    t.newlines(2);
    t.feed("error.");
    let mut search = t.search("error");
    assert!(!search.history_results.is_empty());
    assert!(!search.active_results.is_empty());
    assert!(search.select(t.screen(), Select::Next));

    t.feed("\x1b[3J");
    search.select(t.screen(), Select::Next);
    search.select(t.screen(), Select::Prev);
    for hl in search.matches() {
        t.at(Tag::Screen, hl);
    }
}

/// Not upstream: the pins are gone after `deinit`, and another screen starts the search over.
#[test]
fn pins_are_released() {
    let mut t = Term::unlimited();
    t.feed("Fizz\r\n");
    t.grow_to_pages(3);
    let pins = t.pages().count_tracked_pins();
    let mut search = t.search("Fizz");
    assert!(search.select(t.screen(), Select::Next));
    assert!(t.pages().count_tracked_pins() > pins);

    let mut other = Term::new(2);
    other.feed("Fizz Fizz");
    let mut moved = t.search("Fizz");
    moved.feed(other.screen());
    moved.search_all(other.screen());
    assert_eq!(moved.matches_len(), 2);

    let before = t.pages().count_tracked_pins();
    search.deinit(t.screen());
    assert_eq!(t.pages().count_tracked_pins(), before - 4);
}

/// Not upstream: an incremental search finds what a new one does, whatever happens in between.
#[test]
fn incremental_matches_fresh() {
    let mut seed = 0x5EA2_C4ED_u64;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut t = Term::with_scrollback(4, 60_000);
    let mut search = ScreenSearch::new(t.screen(), b"ab");
    for step in 0..100 {
        for _ in 0..1 + rand(60) {
            match rand(12) {
                0..=4 => t.feed("ab\r\n"),
                5..=7 => t.feed("xxabxxxxxab"),
                8 => t.feed("\r\n\n\n"),
                9 => t.feed("\x1b[HabX"),
                10 => t.feed("\x1b[2J"),
                _ => t.feed("\x1b[2;3Hba"),
            }
        }
        search.reload_active(t.screen());
        search.search_all(t.screen());
        search.feed(t.screen());
        search.search_all(t.screen());
        match rand(4) {
            0 => drop(search.select(t.screen(), Select::Next)),
            1 => drop(search.select(t.screen(), Select::Prev)),
            _ => {}
        }
        let fresh = t.search("ab");
        assert_eq!(t.matches(&search), t.matches(&fresh), "step {step}");
        fresh.deinit(t.screen());
        if let Some(m) = &search.selected {
            // SAFETY: the pins are tracked by this screen.
            let start = unsafe { *m.highlight.start };
            let hl = search.selected_match().unwrap();
            assert!(hl.start_pin().eql(start), "step {step}");
        }
    }
}

/// Not upstream: a search never touches the pins of another screen, even where the other screen's
/// pins reuse the addresses of its own.
#[test]
fn other_screens_keep_their_pins() {
    for _ in 0..20 {
        let mut t = Term::unlimited();
        t.feed("Fizz\r\n");
        t.grow_to_pages(3);
        let mut first = t.search("Fizz");
        assert!(first.select(t.screen(), Select::Next));
        let mut second = t.search("Fizz");
        assert!(second.select(t.screen(), Select::Next));
        drop(t);

        let mut other = Term::new(2);
        other.feed("Fizz Fizz");
        let mut others: Vec<_> = (0..4).map(|_| other.search("Fizz")).collect();
        for search in &mut others {
            assert!(search.select(other.screen(), Select::Prev));
        }
        let pins = other.pages().tracked_pins().to_vec();
        first.deinit(other.screen());
        assert_eq!(other.pages().tracked_pins(), pins);
        second.feed(other.screen());
        second.search_all(other.screen());
        assert_eq!(second.matches_len(), 2);
        assert!(other.pages().tracked_pins().starts_with(&pins));
    }
}

/// Not upstream: a match can start on the last byte loaded, here the first cell of the oldest page.
#[test]
fn single_letter_at_start_of_history() {
    let mut t = Term::unlimited();
    t.feed("a\r\n");
    t.grow_to_pages(3);
    let search = t.search("a");
    assert_eq!(t.matches(&search), [(0, 0, 0, 0)]);
}

/// Not upstream: every search finds the same matches as looking through the unwrapped text, for
/// needles of one letter, with spaces, across wrapped rows, and that can't match.
#[test]
fn matches_plain_text() {
    let mut seed = 0xC0FF_EE11_u64;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..60 {
        let mut t = Term::with_scrollback(1 + rand(6) as CellCountInt, usize::MAX);
        // Long runs cross page boundaries.
        for _ in 0..rand(40) {
            let len = if rand(8) == 0 { 6000 } else { rand(30) };
            let text: String = (0..len)
                .map(|_| ['a', 'b', ' '][rand(3) as usize])
                .collect();
            t.feed(&text);
            t.newlines(rand(3) as usize);
        }
        for needle in [
            "a",
            "ab",
            "a b",
            "bbaab",
            "abababababababab",
            "a\nb",
            "\n",
            "z",
        ] {
            let search = t.search(needle);
            let mut found = t.matches(&search);
            found.sort_by_key(|m| (m.1, m.0));
            if !needle.contains('\n') {
                assert_eq!(
                    found,
                    naive_matches(&mut t, needle),
                    "round {round}, {needle:?}"
                );
            }
            search.deinit(t.screen());
        }
    }
}

/// Not upstream: one line that wraps over several pages has each match once, wherever the active
/// area is, including the matches that cross onto another page.
#[test]
fn wrapped_line_over_pages() {
    let mut t = Term::unlimited();
    let mut two_active_pages = 0;
    while two_active_pages < 12 {
        t.feed("Fizz567");
        let top = t.pages().get_top_left(Tag::Active).node;
        if t.pages().last_node() == top {
            // Only check while the active area is on two pages, and just after.
            if two_active_pages == 0 {
                continue;
            }
        }
        two_active_pages += 1;
        for needle in ["Fizz", "z", "7Fi"] {
            let search = t.search(needle);
            let mut found = t.matches(&search);
            let order = found.clone();
            found.sort_by_key(|m| (m.1, m.0));
            assert_eq!(found, naive_matches(&mut t, needle), "{needle:?}");
            found.reverse();
            assert_eq!(order, found, "newest first, {needle:?}");
            search.deinit(t.screen());
        }
    }
}

/// Not upstream: the active area starts on the first row of its page, and a change to that row
/// completes a match that starts on the page above, after the history was searched.
#[test]
fn new_match_across_the_top_of_the_active_area() {
    let mut t = Term::unlimited();
    loop {
        t.feed("aaaaaaaaaa");
        let top = t.pages().get_top_left(Tag::Active);
        if top.y == 0 && t.pages().total_pages() > 1 {
            break;
        }
    }
    let mut search = t.search("ab");
    assert_eq!(search.matches_len(), 0);
    // The page above can be compressed by the time the active area changes.
    t.pages().compress(CompressionMode::Full);
    assert!(t.pages().memory_usage().compressed_pages > 0);

    for (row, expected) in [("\x1b[Hb", 1), ("\x1b[Ha", 0)] {
        t.feed(row);
        search.reload_active(t.screen());
        search.search_all(t.screen());
        let fresh = t.search("ab");
        assert_eq!(fresh.matches_len(), expected);
        assert_eq!(t.matches(&search), t.matches(&fresh));
        fresh.deinit(t.screen());
    }
}

/// Not upstream: the active area moves on to new pages at any point of the history search, in the
/// middle of a wrapped line. Every match must still be found once.
#[test]
fn active_area_moves_during_the_history_search() {
    let mut seed = 0x7A6E_51DE_u64;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..10 {
        let mut t = Term::unlimited();
        let mut search = ScreenSearch::new(t.screen(), b"abc");
        for _ in 0..12 {
            // Often enough to move on by a page.
            t.feed(&"xabcabxabcc".repeat(rand(250) as usize));
            if rand(4) == 0 {
                t.feed("\r\n");
            }
            search.reload_active(t.screen());
            for _ in 0..rand(3) {
                search.tick();
                if rand(2) == 0 {
                    search.feed(t.screen());
                }
            }
        }
        search.reload_active(t.screen());
        search.search_all(t.screen());
        let fresh = t.search("abc");
        assert_eq!(t.matches(&search), t.matches(&fresh), "round {round}");
        fresh.deinit(t.screen());
    }
}

/// Every place `needle` is on the screen, looking at each unwrapped line.
fn naive_matches(t: &mut Term, needle: &str) -> Vec<(u16, u32, u16, u32)> {
    let mut result = Vec::new();
    let mut line: Vec<(char, u16, u32)> = Vec::new();
    let pages = t.pages();
    let mut row = Some(pages.get_top_left(Tag::Screen));
    let mut y = 0;
    while let Some(pin) = row {
        // SAFETY: the pin is live, and nothing changes the pages.
        let (raw, cells) = unsafe {
            let page = &(*pin.node).data;
            let raw = page.get_row(pin.y.into());
            ((*raw), &*page.get_cells(raw))
        };
        for (x, cell) in (0..).zip(cells) {
            let c = char::from_u32(cell.codepoint()).unwrap();
            line.push((if c == '\0' { ' ' } else { c }, x, y));
        }
        // SAFETY: as above.
        row = unsafe { pin.down(1) };
        y += 1;
        if !raw.wrap() || row.is_none() {
            // Trailing blanks aren't searched, except for spaces that a program wrote.
            let written = line.iter().rposition(|c| c.0 != ' ').map_or(0, |i| i + 1);
            line.truncate(written);
            let text: Vec<char> = line.iter().map(|c| c.0).collect();
            let needle: Vec<char> = needle.chars().collect();
            for (i, window) in text.windows(needle.len()).enumerate() {
                if window == needle {
                    let (start, end) = (line[i], line[i + needle.len() - 1]);
                    result.push((start.1, start.2, end.1, end.2));
                }
            }
            line.clear();
        }
    }
    result
}

#[test]
fn feed_after_complete_discovers_prepended_history() {
    let mut t = Term::unlimited();
    t.feed("st\r\nTest\r\n");
    t.grow_to_pages(2);
    t.newlines(2);
    t.feed("Test");
    let mut search = t.search("Test");
    assert_eq!(search.matches_len(), 2);
    assert!(search.select(t.screen(), Select::Prev));
    let selected = search.selected_match().unwrap().untracked().start;
    assert!(t.pages().prepend_history(
        super::super::history_page(b"Test", b"xxxxxxxxTe", true),
        true
    ));
    search.feed(t.screen());
    search.search_all(t.screen());
    assert_eq!(search.matches_len(), 4);
    assert_eq!(
        search.selected_match().unwrap().untracked().start.node,
        selected.node
    );
    search.deinit(t.screen());
}
