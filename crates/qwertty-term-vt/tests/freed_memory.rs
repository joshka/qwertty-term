//! Positions that outlive what they point at.
//!
//! None of this may read freed memory, so run it under Miri:
//!
//! ```sh
//! MIRIFLAGS="-Zmiri-disable-isolation -Zmiri-permissive-provenance" \
//!     cargo +nightly miri test -p qwertty-term-vt --test freed_memory
//! ```
//!
//! Positions that borrow the terminal instead have `compile_fail` examples in their documentation:
//! `GridRef` and `pagelist::Cell`.
#![forbid(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use qwertty_term_vt::highlight::Untracked;
use qwertty_term_vt::pagelist::Pin;
use qwertty_term_vt::point::{Coordinate, Point, Tag};
use qwertty_term_vt::render::RenderState;
use qwertty_term_vt::screen::selection::{Adjustment, Order, Selection};
use qwertty_term_vt::screen::selection_gesture::{
    DEFAULT_BEHAVIORS, Drag, Geometry, Press, SelectionGesture,
};
use qwertty_term_vt::screen::{Scroll, SelectLine};
use qwertty_term_vt::search::{Results, Select, SelectScroll, TerminalSearch};
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

fn terminal(text: &[u8]) -> Terminal {
    let options = Options {
        cols: 10,
        rows: 4,
        ..Default::default()
    };
    let mut stream = Stream::new(TerminalHandler::new(Terminal::new(options).unwrap()));
    stream.feed(text);
    stream.handler.terminal
}

fn pin(t: &Terminal, x: u16, y: u32) -> Pin {
    t.screen().pages().pin(Point::active(x, y)).unwrap()
}

/// Every kind of selection of a terminal that is gone, including the screen's own.
fn gone() -> Vec<Selection> {
    let mut t = terminal(b"one two\r\nthree");
    let (a, b) = (pin(&t, 1, 0), pin(&t, 3, 1));
    let (c, d) = (pin(&t, 3, 0), pin(&t, 1, 1));
    t.screen_mut().select(Some(Selection::init(a, b, false)));
    vec![
        t.screen().selection().unwrap(),
        Selection::init(a, b, false),
        Selection::init(b, a, false),
        // These two are ordered by swapping columns, which looks at the page width.
        Selection::init(c, d, true),
        Selection::init(d, c, true),
    ]
}

/// Methods whose result can't say that the selection is not there panic instead.
fn panics<T>(f: impl FnOnce() -> T) -> bool {
    catch_unwind(AssertUnwindSafe(f)).is_err()
}

#[test]
fn selections_of_a_dropped_terminal() {
    // Made first, so that its page can't reuse the address of one that is dropped.
    let mut t = terminal(b"other");
    for sel in gone() {
        assert!(sel.eql(&sel));
        assert_eq!(t.screen().selection_string(&sel, true), "");
        t.screen_mut().select(Some(sel));
        assert!(t.screen().selection().is_none());
        assert!(t.selection_text(true).is_none());
        RenderState::new().update(&mut t);

        let pages = t.screen().pages();
        let here = pin(&t, 0, 0);
        for adjustment in [
            Adjustment::Left,
            Adjustment::Right,
            Adjustment::Up,
            Adjustment::Down,
            Adjustment::Home,
            Adjustment::End,
            Adjustment::PageUp,
            Adjustment::PageDown,
            Adjustment::BeginningOfLine,
            Adjustment::EndOfLine,
        ] {
            let mut moved = sel;
            moved.adjust(pages, adjustment);
            assert!(moved.eql(&sel));
        }
        assert!(panics(|| sel.order(pages)));
        assert!(panics(|| sel.top_left(pages)));
        assert!(panics(|| sel.bottom_right(pages)));
        assert!(panics(|| sel.ordered(pages, Order::Forward)));
        assert!(panics(|| sel.contains(pages, here)));
        assert!(panics(|| sel.contained_row(pages, here)));
        let valid = Selection::init(here, here, false);
        assert!(panics(|| valid.contains(pages, sel.start())));
        assert!(valid.contained_row(pages, sel.start()).is_none());
    }
}

#[test]
fn a_selection_replaced_or_cleared_on_the_same_screen() {
    let mut t = terminal(b"one two");
    let sel = Selection::init(pin(&t, 0, 0), pin(&t, 2, 0), false);
    t.screen_mut().select(Some(sel));
    let copy = t.screen().selection().unwrap();
    t.screen_mut().clear_selection();
    assert!(copy.eql(&sel));
    assert_eq!(t.screen().selection_string(&copy, true), "one");
}

#[test]
fn pins_of_a_dropped_terminal() {
    // Made first, so that its page can't reuse the address of one that is dropped.
    let mut t = terminal(b"other");
    let old = pin(&terminal(b"one"), 1, 1);
    let screen = t.screen_mut();
    assert!(!screen.pages().pin_is_valid(old));
    assert!(screen.pages().point_from_pin(Tag::Screen, old).is_none());
    assert!(screen.track(old).is_none());
    screen.scroll(Scroll::Pin(old));
    assert!(screen.select_word(old, &[]).is_none());
    assert!(screen.select_word_between(old, old, &[]).is_none());
    assert!(screen.select_output(old).is_none());
    assert!(screen.select_line(SelectLine::new(old)).is_none());
    assert!(screen.line_iterator(old).next().is_none());
    let highlight = Untracked {
        start: old,
        end: old,
    };
    assert!(screen.track_highlight(highlight).is_none());
    RenderState::new().update(&mut t);
}

#[test]
fn pins_of_a_pruned_page() {
    let mut t = terminal(b"one");
    let old = pin(&t, 0, 0);
    let tracked = t.screen_mut().track(old).unwrap();
    t.set_scrollback_max_bytes(Some(1));
    let mut stream = Stream::new(TerminalHandler::new(t));
    for _ in 0..5_000 {
        stream.feed(b"another line\r\n");
    }
    let screen = stream.terminal_mut().screen_mut();
    // The page may have been reused, so the old pin can be valid again.
    screen.select_word(old, &[]);
    screen.selection_string(&Selection::init(old, old, true), true);
    assert!(screen.pages().resolve(&tracked).unwrap().garbage);
}

#[test]
fn a_tracked_pin_outlives_its_terminal() {
    let mut t = terminal(b"one");
    let at = pin(&t, 0, 0);
    let tracked = t.screen_mut().track(at).unwrap();
    let highlight = Untracked { start: at, end: at };
    let highlight = t.screen_mut().track_highlight(highlight).unwrap();
    drop(t);
    let t = terminal(b"other");
    assert!(t.screen().pages().resolve(&tracked).is_none());
    assert!(highlight.untracked(t.screen().pages()).is_none());
}

#[test]
fn matches_of_a_dropped_terminal() {
    let mut t = terminal(b"one two one");
    let mut search = TerminalSearch::new(b"one");
    search.feed(&mut t, true);
    search.select(&mut t, Select::Next, SelectScroll::IfNeeded);
    let found = search.active_screen_search().unwrap();
    let found: Vec<_> = found.matches().cloned().collect();
    assert_eq!(found.len(), 2);

    // Made first, so that its page can't reuse the address of the one that is dropped.
    let other = terminal(b"one");
    drop(t);
    let mut t = other;
    for hl in &found {
        assert!(!t.screen().pages().chunk_is_valid(&hl.chunks[0]));
        let sel = Selection::init(hl.start_pin(), hl.end_pin(), false);
        assert_eq!(t.screen().selection_string(&sel, true), "");
        t.screen_mut().scroll(Scroll::Pin(hl.start_pin()));
    }
    // The search itself starts over in the other terminal.
    search.refresh(&mut t, Results::Selected);
    search.feed(&mut t, true);
    while search.status() == qwertty_term_vt::search::Status::Running {
        search.tick();
    }
    assert_eq!(search.active_screen_search().unwrap().matches_len(), 1);
}

#[test]
fn a_gesture_moves_to_another_terminal() {
    let mut t = terminal(b"one");
    let mut gesture = SelectionGesture::new();
    let press = |t: &Terminal| Press {
        time: Some(Duration::ZERO),
        pin: pin(t, 0, 0),
        xpos: 0.0,
        ypos: 0.0,
        max_distance: 10.0,
        repeat_interval: Duration::from_secs(1),
        word_boundary_codepoints: &[],
        behaviors: DEFAULT_BEHAVIORS,
    };
    let event = press(&t);
    gesture.press(&mut t, event);
    assert!(gesture.anchor(&t.screens).is_some());
    drop(t);

    let mut t = terminal(b"two");
    assert!(gesture.anchor(&t.screens).is_none());
    let drag = Drag {
        pin: pin(&t, 2, 0),
        xpos: 20.0,
        ypos: 5.0,
        rectangle: false,
        word_boundary_codepoints: &[],
        geometry: Geometry {
            columns: 10,
            cell_width: 10,
            padding_left: 0,
            screen_height: 40,
        },
    };
    assert!(gesture.drag(&t, drag).is_none());
    let event = press(&t);
    gesture.press(&mut t, event);
    let at = gesture.anchor(&t.screens).unwrap();
    let point = t.screen().pages().point_from_pin(Tag::Active, at).unwrap();
    assert_eq!(point.coord, Coordinate { x: 0, y: 0 });
}
