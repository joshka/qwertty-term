//! Ports of the `render.zig` tests, except the image ones, which are in `image/tests.rs`.
//!
//! "render update retries rows after OOM" has no port: allocation failure aborts in Rust.

use super::*;
use crate::highlight::Chunk;
use crate::point::Point;
use crate::stream::{Stream, TerminalHandler};
use crate::terminal::{Options, ScrollViewport};

struct Term(Stream<TerminalHandler>);

impl Term {
    fn new(cols: CellCountInt, rows: CellCountInt) -> Term {
        Term::with_scrollback(cols, rows, 1_000_000)
    }

    fn with_scrollback(cols: CellCountInt, rows: CellCountInt, max_scrollback: usize) -> Term {
        Term(Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols,
                rows,
                max_scrollback_bytes: Some(max_scrollback),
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

    /// Lines "0", "1", ... each followed by a newline.
    fn numbered_lines(&mut self, n: usize) {
        for i in 0..n {
            self.feed(&format!("{i}\r\n"));
        }
    }

    fn select(&mut self, start: (u16, u32), end: (u16, u32), rectangle: bool) {
        let screen = self.t().screen_mut();
        let pin = |(x, y)| screen.pages.pin(Point::active(x, y)).unwrap();
        let sel = Selection::init(pin(start), pin(end), rectangle);
        screen.select(Some(sel));
    }

    fn state(&mut self) -> RenderState {
        let mut state = RenderState::new();
        state.update(self.t());
        state
    }
}

fn cp(state: &RenderState, y: usize, x: usize) -> u32 {
    state.row_data[y].cells()[x].codepoint()
}

/// The number written on a row by `numbered_lines`, or `None` if the row is empty.
fn row_number(state: &RenderState, index: usize) -> Option<u32> {
    let mut result = None;
    for cell in state.row_data[index].cells() {
        let Some(digit) = char::from_u32(cell.codepoint()).and_then(|c| c.to_digit(10)) else {
            break;
        };
        result = Some(result.unwrap_or(0) * 10 + digit);
    }
    result
}

fn overscan(above: CellCountInt, below: CellCountInt) -> Overscan {
    Overscan { above, below }
}

// "styled"
#[test]
fn full_screen() {
    let mut t = Term::new(80, 24);
    t.feed("\x1b#8");
    let state = t.state();
    assert_eq!((state.rows, state.cols), (24, 80));
    assert_eq!(state.row_data.len(), 24);
}

// "basic text"
#[test]
fn basic_text() {
    let mut t = Term::new(10, 3);
    t.feed("ABCD");
    let state = t.state();
    assert_eq!(state.row_data.len(), 3);
    assert!(state.row_data.iter().all(|r| r.cells().len() == 10));
    for (x, c) in "ABCD\0".chars().enumerate() {
        assert_eq!(cp(&state, 0, x), c as u32);
    }
}

// "styled text"
#[test]
fn styled_text() {
    let mut t = Term::new(10, 3);
    t.feed("\x1b[1mA\x1b[0;3mB\x1b[0;4mC");
    let state = t.state();
    let row = &state.row_data[0];
    assert_eq!(cp(&state, 0, 0), 'A' as u32);
    assert!(row.style(0).flags.bold);
    assert_eq!(cp(&state, 0, 1), 'B' as u32);
    assert!(!row.style(1).flags.bold);
    assert!(row.style(1).flags.italic);
    assert_eq!(cp(&state, 0, 2), 'C' as u32);
    assert_eq!(cp(&state, 0, 3), 0);
    assert!(row.style(3).is_default());
}

/// Check that an incremental update left the same contents as a rebuild from scratch.
///
/// The terminal may change wrap and prompt flags without dirtying the row, so those can differ.
fn assert_same(incremental: &RenderState, fresh: &RenderState) {
    assert_eq!(
        (fresh.rows, fresh.cols),
        (incremental.rows, incremental.cols)
    );
    assert_eq!(fresh.cursor.active, incremental.cursor.active);
    assert_eq!(fresh.cursor.viewport, incremental.cursor.viewport);
    assert_eq!(fresh.cursor.cell.cval(), incremental.cursor.cell.cval());
    assert_eq!(fresh.overscan, incremental.overscan);
    assert_eq!(fresh.row_data_range(), incremental.row_data_range());
    assert_eq!(fresh.row_data.len(), incremental.row_data.len());

    let visual = |mut raw: page::Row| {
        raw.set_wrap(false);
        raw.set_wrap_continuation(false);
        raw.set_semantic_prompt(page::SemanticPrompt::None);
        raw.cval()
    };
    for y in fresh.row_data_range() {
        let (new, old) = (&fresh.row_data[y], &incremental.row_data[y]);
        assert!(new.pin.eql(old.pin), "pin of row {y}");
        assert_eq!(new.id(), old.id(), "row {y}");
        assert_eq!(visual(new.raw), visual(old.raw), "row {y}");
        assert_eq!(new.cells().len(), old.cells().len());
        for x in 0..new.cells().len() {
            assert_eq!(new.cells()[x].cval(), old.cells()[x].cval(), "{x},{y}");
            assert_eq!(new.style(x), old.style(x), "style of {x},{y}");
            assert_eq!(new.grapheme(x), old.grapheme(x), "grapheme of {x},{y}");
        }
    }
}

/// Random terminal operations between updates. This is what checks the dirty tracking: a change
/// that sets no dirty flag leaves a stale row behind.
fn incremental_matches_fresh(request: Overscan) {
    let mut seed = 0xB0BA_CAFE_u64;
    // xorshift64: any fixed sequence will do. Returns a number in `lo..=hi`.
    let mut rand = |lo: u64, hi: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + seed % (hi - lo + 1)
    };

    let mut t = Term::with_scrollback(20, 8, 500);
    let mut incremental = RenderState::new();
    incremental.overscan_request = request;

    for _ in 0..300 {
        for _ in 0..rand(1, 6) {
            match rand(0, 18) {
                0..=2 => {
                    for _ in 0..rand(1, 30) {
                        let c = rand(b'A'.into(), b'Z'.into()) as u8 as char;
                        t.feed(&c.to_string());
                    }
                }
                3 | 4 => {
                    for _ in 0..rand(1, 10) {
                        t.feed("x\r\n");
                    }
                }
                5 => t.feed(&format!("\x1b[{};{}H", rand(1, 8), rand(1, 20))),
                6 => t.feed(
                    [
                        "\x1b[1m",
                        "\x1b[48;2;30;60;90m",
                        "\x1b[38;5;120m",
                        "\x1b[0m",
                    ][rand(0, 3) as usize],
                ),
                7 => t.feed(
                    ["\x1b[K", "\x1b[1K", "\x1b[J", "\x1b[2J", "\x1b[3J"][rand(0, 4) as usize],
                ),
                8 => t.feed(&format!("\x1b[{}L", rand(1, 4))),
                9 => t.feed(&format!("\x1b[{}M", rand(1, 4))),
                10 => t.feed(&format!("\x1b[{}S", rand(1, 4))),
                11 => t.feed(&format!("\x1b[{}T", rand(1, 4))),
                12 => {
                    let top = rand(1, 4);
                    t.feed(&format!("\x1b[{top};{}r", rand(top + 1, 8)));
                }
                13 => t.feed(&format!("\x1b[{}@", rand(1, 5))),
                14 => t.feed(&format!("\x1b[{}P", rand(1, 5))),
                15 => t.feed("\x1bM"),
                16 => t.feed("字👨‍👩‍👧"),
                17 => t.feed(["\x1b[?1049h", "\x1b[?1049l"][rand(0, 1) as usize]),
                _ => t.feed("\x1b#8"),
            }
        }
        match rand(0, 9) {
            0 => t.t().scroll_viewport(ScrollViewport::Delta(-3)),
            1 => t.t().scroll_viewport(ScrollViewport::Delta(2)),
            2 => t.t().scroll_viewport(ScrollViewport::Bottom),
            3 => t.t().scroll_viewport(ScrollViewport::Top),
            _ => {}
        }

        // First, since it uses up the dirty flags. A new state redraws everything regardless.
        incremental.update(t.t());
        let mut fresh = RenderState::new();
        fresh.overscan_request = request;
        fresh.update(t.t());
        assert_same(&incremental, &fresh);
    }
}

// "incremental updates match full rebuild"
#[test]
fn incremental_updates_match_full_rebuild() {
    incremental_matches_fresh(Overscan::default());
}

// "incremental updates match full rebuild with overscan"
#[test]
fn incremental_updates_match_full_rebuild_with_overscan() {
    incremental_matches_fresh(overscan(2, 1));
}

// "begin and end update"
#[test]
fn begin_and_end_update() {
    let mut t = Term::new(10, 3);
    t.feed("\x1b[1mAB\x1b[0;3mC");
    let mut state = RenderState::new();
    state.begin_update(t.t());
    let runs = &state.pending_styles;
    assert_eq!(runs.len(), 2);
    assert_eq!((runs[0].y, runs[0].run.start, runs[0].run.end), (0, 0, 2));
    assert!(runs[0].run.style.flags.bold);
    assert_eq!((runs[1].y, runs[1].run.start, runs[1].run.end), (0, 2, 3));
    assert!(runs[1].run.style.flags.italic);

    state.end_update();
    assert!(state.pending_styles.is_empty());
    let row = &state.row_data[0];
    assert!(row.style(0).flags.bold);
    assert!(row.style(1).flags.bold);
    assert!(row.style(2).flags.italic);
}

// "endUpdate skips unchanged style runs"
#[test]
fn end_update_skips_unchanged_style_runs() {
    let mut t = Term::new(10, 3);
    t.feed("\x1b[1mAB");
    let mut state = t.state();
    assert_eq!(state.row_data[0].applied_styles.len(), 1);
    assert!(state.row_data[0].applied_styles[0].style.flags.bold);
    assert!(state.row_data[0].style(0).flags.bold);

    // New text with the same style.
    t.feed("\x1b[1;1H\x1b[1mXY");
    state.update(t.t());
    assert_eq!(cp(&state, 0, 0), 'X' as u32);
    assert!(state.row_data[0].style(0).flags.bold);
    assert!(state.row_data[0].style(1).flags.bold);

    // A new style.
    t.feed("\x1b[1;1H\x1b[0;3mZW");
    state.update(t.t());
    let row = &state.row_data[0];
    assert_eq!(cp(&state, 0, 0), 'Z' as u32);
    assert!(!row.style(0).flags.bold);
    assert!(row.style(0).flags.italic);
    assert_eq!(row.applied_styles.len(), 1);
    assert!(row.applied_styles[0].style.flags.italic);
}

/// Not upstream: styles stay right when several begins happen before one end.
#[test]
fn repeated_begin_update() {
    let mut t = Term::new(10, 2);
    let mut state = t.state();
    t.feed("\x1b[1mABCD");
    state.begin_update(t.t());
    t.feed("\x1b[1;1H\x1b[0;3mEF\x1b[0m\x1b[K");
    state.begin_update(t.t());
    state.end_update();
    assert_same(&state, &t.state());
    t.feed("\x1b[1;1H\x1b[1mABCD");
    state.update(t.t());
    assert_same(&state, &t.state());
}

// "bg color cells"
#[test]
fn bg_color_cells() {
    let mut t = Term::new(10, 3);
    t.feed("\x1b[1mA\x1b[48;5;1m\x1b[K");
    let state = t.state();
    let row = &state.row_data[0];
    assert_eq!(cp(&state, 0, 0), 'A' as u32);
    assert!(row.style(0).flags.bold);
    for cell in &row.cells()[1..] {
        assert_eq!(cell.content_tag(), ContentTag::BgColorPalette);
        let palette = &state.colors.palette;
        assert_eq!(Style::default().bg(cell, palette), Some(palette[1]));
    }
    // Only the styled cell has a run.
    assert_eq!(row.applied_styles.len(), 1);
    assert_eq!(
        (row.applied_styles[0].start, row.applied_styles[0].end),
        (0, 1)
    );
}

// "grapheme"
#[test]
fn grapheme() {
    let mut t = Term::new(10, 3);
    t.feed("A👨\u{200D}");
    let state = t.state();
    let row = &state.row_data[0];
    assert_eq!(cp(&state, 0, 0), 'A' as u32);
    assert!(row.grapheme(0).is_empty());
    assert_eq!(cp(&state, 0, 1), 0x1F468);
    assert_eq!(row.cells()[1].wide(), Wide::Wide);
    assert_eq!(row.grapheme(1), [0x200D]);
    assert_eq!(cp(&state, 0, 2), 0);
    assert_eq!(row.cells()[2].wide(), Wide::SpacerTail);
}

// "grapheme runs"
#[test]
fn grapheme_runs() {
    let mut t = Term::new(10, 2);
    t.feed("e\u{301}o\u{308}\x1b[1mXa\u{300}u\u{302}Y\x1b[0;41m\x1b[K");
    let state = t.state();
    let row = &state.row_data[0];
    let expected: [(char, &[u32], bool); 6] = [
        ('e', &[0x301], false),
        ('o', &[0x308], false),
        ('X', &[], true),
        ('a', &[0x300], true),
        ('u', &[0x302], true),
        ('Y', &[], true),
    ];
    for (x, (c, extra, bold)) in expected.into_iter().enumerate() {
        assert_eq!(cp(&state, 0, x), c as u32);
        assert_eq!(row.grapheme(x), extra);
        assert_eq!(row.style(x).flags.bold, bold);
    }
    for cell in &row.cells()[6..] {
        assert_eq!(cell.content_tag(), ContentTag::BgColorPalette);
        assert_eq!(cell.color_palette(), 1);
    }
}

// "cursor state in viewport"
#[test]
fn cursor_state_in_viewport() {
    let mut t = Term::new(10, 5);
    t.feed("A\x1b[H");
    let mut state = t.state();
    let viewport = |state: &RenderState| state.cursor.viewport.map(|v| (v.x, v.y));
    assert_eq!(state.cursor.active, Coordinate { x: 0, y: 0 });
    assert_eq!(viewport(&state), Some((0, 0)));
    assert_eq!(state.cursor.cell.codepoint(), 'A' as u32);
    assert!(state.cursor.style.is_default());

    t.feed("\x1b[1m");
    state.update(t.t());
    assert!(state.cursor.style.flags.bold);

    t.feed("\x1b[0m\x1b[2;3H");
    state.update(t.t());
    assert_eq!(state.cursor.active, Coordinate { x: 2, y: 1 });
    assert_eq!(viewport(&state), Some((2, 1)));
}

/// Not upstream: `wide_tail` and the mode fields.
#[test]
fn cursor_flags() {
    let mut t = Term::new(10, 2);
    t.feed("宽\x1b[1;2H\x1b[?25l\x1b[?12h\x1b[5 q");
    let state = t.state();
    assert!(state.cursor.viewport.unwrap().wide_tail);
    assert!(!state.cursor.visible);
    assert!(state.cursor.blinking);
    assert_eq!(state.cursor.visual_style, CursorStyle::Bar);
}

// "cursor state out of viewport"
#[test]
fn cursor_state_out_of_viewport() {
    let mut t = Term::new(10, 2);
    t.feed("A\r\nB\r\nC\r\nD\r\n");
    let mut state = t.state();
    assert_eq!(state.cursor.active, Coordinate { x: 0, y: 1 });
    assert_eq!(state.cursor.viewport.map(|v| (v.x, v.y)), Some((0, 1)));

    t.t().scroll_viewport(ScrollViewport::Top);
    state.update(t.t());
    assert_eq!(state.cursor.active, Coordinate { x: 0, y: 1 });
    assert_eq!(state.cursor.viewport, None);
}

// "dirty state"
#[test]
fn dirty_state() {
    let mut t = Term::new(10, 5);
    let mut state = t.state();
    assert_eq!(state.dirty, Dirty::Full);
    state.clean();

    state.update(t.t());
    assert_eq!(state.dirty, Dirty::False);
    assert!(state.row_data.iter().all(|r| !r.dirty));

    t.feed("A");
    state.update(t.t());
    assert_eq!(state.dirty, Dirty::Partial);
    assert!(state.row_data[0].dirty);
    assert!(!state.row_data[1].dirty);
}

// "colors"
#[test]
fn colors() {
    let mut t = Term::new(10, 5);
    let mut state = t.state();
    t.feed("\x1b]12;#FF0000\x07");
    state.update(t.t());
    assert_eq!(state.colors.cursor, Some(Rgb::new(0xFF, 0, 0)));
    t.feed("\x1b]4;0;#FFFFFF\x07");
    state.update(t.t());
    assert_eq!(state.colors.palette[0], Rgb::new(0xFF, 0xFF, 0xFF));
}

/// Not upstream: each color counts by itself, is swapped by reverse color mode, and goes back to its
/// default when a program resets it.
#[test]
fn each_color_follows_the_terminal() {
    let (black, white) = (Rgb::new(0, 0, 0), Rgb::new(0xFF, 0xFF, 0xFF));
    let (red, blue) = (Rgb::new(0xFF, 0, 0), Rgb::new(0, 0, 0xFF));
    let mut t = Term::new(10, 5);
    let mut state = t.state();
    let mut check = |input: &str, background, foreground| {
        t.feed(input);
        state.update(t.t());
        let colors = (state.colors.background, state.colors.foreground);
        assert_eq!(colors, (background, foreground), "{input:?}");
    };
    check("", black, white);
    check("\x1b]10;#FF0000\x07", black, red);
    check("\x1b[?5h", red, black);
    check("\x1b]11;#0000FF\x07", red, blue);
    check("\x1b[?5l", blue, red);
    check("\x1b]110\x07", blue, white);
    check("\x1b]111\x07", black, white);
}

/// Not upstream (yet, see ghostty-org/ghostty#15676): a combining character that arrives after an
/// update is drawn by the next one.
#[test]
fn combining_character_after_an_update() {
    for clusters in [false, true] {
        let mut t = Term::new(5, 2);
        t.feed(if clusters {
            "\x1b[?2027h"
        } else {
            "\x1b[?2027l"
        });
        t.feed("xe");
        let mut state = t.state();
        t.feed("\u{301}");
        state.update(t.t());
        assert_ne!(state.dirty, Dirty::False);
        assert!(state.row_data[0].dirty);
    }
}

fn selections(state: &RenderState) -> Vec<Option<[CellCountInt; 2]>> {
    state.row_data.iter().map(|r| r.selection).collect()
}

// "selection single line"
#[test]
fn selection_single_line() {
    let mut t = Term::new(10, 3);
    t.select((0, 1), (2, 1), false);
    let mut state = t.state();
    assert_eq!(selections(&state), [None, Some([0, 2]), None]);

    t.t().screen_mut().select(None);
    state.update(t.t());
    assert_eq!(selections(&state), [None; 3]);
}

// "selection multiple lines"
#[test]
fn selection_multiple_lines() {
    let mut t = Term::new(10, 3);
    t.select((0, 1), (2, 2), false);
    assert_eq!(selections(&t.state()), [None, Some([0, 9]), Some([0, 2])]);
}

#[test]
fn selection_of_a_dropped_terminal_is_not_drawn() {
    let terminal = || {
        Terminal::new(crate::terminal::Options {
            cols: 10,
            rows: 3,
            ..Default::default()
        })
        .unwrap()
    };
    // Made first, so that it cannot reuse the memory of `other`.
    let mut t = terminal();
    let other = terminal();
    let pin = other.screen().pages.pin(Point::active(1, 1)).unwrap();
    let foreign = Selection::init(pin, pin, false);
    drop(other);

    let null = Selection::init(Pin::default(), Pin::default(), false);
    for sel in [foreign, null] {
        t.screen_mut().select(Some(sel));
        assert!(t.screen().selection().is_none());
        let mut state = RenderState::new();
        for _ in 0..2 {
            state.begin_update(&mut t);
            assert_eq!(selections(&state), [None; 3]);
        }
    }
}

// "selection starting on wide char spacer tail"
#[test]
fn selection_starting_on_spacer_tail() {
    let mut t = Term::new(10, 3);
    t.feed("a宽b");
    t.select((3, 0), (2, 0), false);
    assert_eq!(selections(&t.state()), [Some([1, 3]), None, None]);
}

// "selection ending on wide char spacer head"
#[test]
fn selection_ending_on_spacer_head() {
    let mut t = Term::new(10, 3);
    t.feed("abcdefghi宽\x1b[1;10H");
    let mut state = RenderState::new();

    // A rectangle doesn't extend to the wrapped character.
    t.select((7, 0), (9, 0), true);
    state.update(t.t());
    assert_eq!(selections(&state), [Some([7, 9]), None, None]);

    t.select((7, 0), (9, 0), false);
    state.update(t.t());
    assert_eq!(selections(&state), [Some([7, 9]), Some([0, 0]), None]);

    // Without the spacer head, the next row isn't selected and must be drawn again.
    state.clean();
    t.feed("Z");
    state.update(t.t());
    assert_eq!(state.row_data[1].selection, None);
    assert!(state.row_data[1].dirty);
    assert!(!state.row_data[2].dirty);
}

// "linkCells"
#[test]
fn link_cells() {
    let mut t = Term::new(10, 5);
    t.feed("\x1b]8;;http://example.com\x1b\\LINK\x1b]8;;\x1b\\");
    let state = t.state();
    let expected = [0, 1, 2, 3].map(|x| Coordinate { x, y: 0 });
    assert_eq!(state.link_cells(t.t(), Coordinate { x: 0, y: 0 }), expected);
    assert!(
        state
            .link_cells(t.t(), Coordinate { x: 4, y: 0 })
            .is_empty()
    );
}

// "linkCells with scrollback spanning pages"
#[test]
fn link_cells_with_scrollback_spanning_pages() {
    let (viewport_rows, tail_rows) = (10, 5);
    let cols = page::Capacity::std().cols;
    let mut t = Term::with_scrollback(cols, viewport_rows, 10_000);
    // SAFETY: the first page is live.
    let first_page_rows = unsafe {
        let pages = &t.t().screen().pages;
        let first = pages.get_top_left(Tag::Screen).node;
        pages.node_data(first).capacity.rows
    };
    for _ in 0..first_page_rows {
        t.feed("\r\n");
    }
    t.feed("\x1b]8;;http://example.com\x1b\\LINK\x1b]8;;\x1b\\");
    for _ in 0..tail_rows - 1 {
        t.feed("\r\n");
    }
    let state = t.state();
    let point = Coordinate {
        x: 0,
        y: u32::from(viewport_rows - tail_rows),
    };
    assert_eq!(state.link_cells(t.t(), point).len(), 4);
}

// "linkCells with invalid viewport point"
#[test]
fn link_cells_with_invalid_viewport_point() {
    let mut t = Term::new(10, 5);
    let state = t.state();
    for (x, y) in [(0, 15), (20, 0)] {
        assert!(state.link_cells(t.t(), Coordinate { x, y }).is_empty());
    }
}

/// Not upstream, where this would read freed or moved memory.
#[test]
fn link_cells_of_another_terminal_are_empty() {
    let mut t = Term::new(10, 5);
    t.feed("\x1b]8;;http://example.com\x1b\\LINK\x1b]8;;\x1b\\");
    let state = t.state();
    let point = Coordinate { x: 0, y: 0 };
    assert!(state.link_cells(Term::new(4, 2).t(), point).is_empty());
}

// "string"
#[test]
fn string() {
    let mut t = Term::new(5, 2);
    t.feed("AB");
    let state = t.state();
    let mut out = String::new();
    let mut map = Vec::new();
    state.string(&mut out, Some(&mut map));
    assert_eq!(out, "AB\0\0\0\n\0\0\0\0\0\n");
    assert_eq!(map.len(), out.len());
    assert_eq!(map[1], Coordinate { x: 1, y: 0 });
    assert_eq!(map[5], Coordinate { x: 5, y: 0 });
    assert_eq!(map[6], Coordinate { x: 0, y: 1 });
}

// "flattened highlights require matching page serial"
#[test]
fn flattened_highlights_require_matching_page_serial() {
    let mut t = Term::new(10, 3);
    let mut state = t.state();
    state.clean();
    let (pin, serial) = (state.row_data[0].pin, state.row_data[0].serial);
    let live = t.t().screen().pages.get_top_left(Tag::Viewport);
    assert!(pin.eql(live));

    // The same node address with another generation is another page.
    let mut hl = Flattened {
        chunks: vec![Chunk {
            node: pin.node,
            serial: serial ^ 1,
            start: pin.y,
            end: pin.y + 1,
        }],
        top_x: 2,
        bot_x: 4,
    };
    state.update_highlights_flattened(42, std::slice::from_ref(&hl));
    assert!(state.row_data[0].highlights.is_empty());
    assert!(!state.row_data[0].dirty);
    assert_eq!(state.dirty, Dirty::False);

    hl.chunks[0].serial = serial;
    state.update_highlights_flattened(42, &[hl]);
    let range = [2, 4];
    assert_eq!(state.row_data[0].highlights, [Highlight { tag: 42, range }]);
    assert!(state.row_data[0].dirty);
    assert_eq!(state.dirty, Dirty::Partial);
}

// "dirty row resets highlights"
#[test]
fn dirty_row_resets_highlights() {
    let mut t = Term::new(10, 3);
    t.feed("ABC");
    let mut state = t.state();
    state.clean();
    let range = [0, 2];
    state.row_data[0]
        .highlights
        .push(Highlight { tag: 1, range });
    t.feed("\x1b[HX");
    state.update(t.t());
    assert!(state.row_data[0].highlights.is_empty());
}

// "overscan zero request unchanged"
#[test]
fn overscan_zero_request_unchanged() {
    let mut t = Term::new(10, 10);
    t.numbered_lines(50);
    let mut state = RenderState::new();
    for scrolled in [false, true] {
        if scrolled {
            t.t().scroll_viewport(ScrollViewport::Delta(-5));
        }
        state.update(t.t());
        assert_eq!(state.row_data.len(), 10);
        assert_eq!(state.row_data_range(), 0..10);
        assert_eq!(state.overscan, overscan(0, 0));
        assert_eq!(state.viewport_start(), 0);
    }
    assert_eq!(row_number(&state, 0), Some(36));
}

// "overscan row_data layout"
#[test]
fn overscan_row_data_layout() {
    let mut t = Term::new(10, 10);
    // Rows 0..50 hold numbers and row 50 is empty, so the active area is 41..=50.
    t.numbered_lines(50);
    let mut state = RenderState::new();
    state.overscan_request = overscan(3, 2);

    // The viewport follows the active area, so there is nothing below it.
    state.update(t.t());
    assert_eq!(state.overscan, overscan(3, 0));
    assert_eq!(state.row_data.len(), 15);
    assert_eq!(state.row_data_range(), 0..13);
    assert_eq!(state.viewport_start(), 3);
    assert_eq!(state.viewport_y(0), -3);
    assert_eq!(state.viewport_y(3), 0);
    let plain = t.state();
    for (a, b) in state.row_data[3..].iter().zip(&plain.row_data) {
        assert!(a.pin.eql(b.pin));
        assert_eq!(a.raw.cval(), b.raw.cval());
        assert!(a.cells() == b.cells());
    }
    assert_eq!(row_number(&state, 3), Some(41));
    assert_eq!(row_number(&state, 0), Some(38));
    assert_eq!(row_number(&state, 2), Some(40));

    // In the history, both sides are complete.
    t.t().scroll_viewport(ScrollViewport::Delta(-5));
    state.update(t.t());
    assert_eq!(state.overscan, overscan(3, 2));
    assert_eq!(state.row_data_range(), 0..15);
    assert_eq!(row_number(&state, 3), Some(36));
    assert_eq!(row_number(&state, 2), Some(35));
    assert_eq!(row_number(&state, 13), Some(46));
    assert_eq!(row_number(&state, 14), Some(47));

    // At the top, there is nothing above.
    t.t().scroll_viewport(ScrollViewport::Top);
    state.update(t.t());
    assert_eq!(state.overscan, overscan(0, 2));
    assert_eq!(state.row_data_range(), 3..15);
    assert_eq!(state.row_data.len(), 15);
    assert_eq!(row_number(&state, 3), Some(0));

    t.t().scroll_viewport(ScrollViewport::Row(1));
    state.update(t.t());
    assert_eq!(state.overscan.above, 1);
    assert_eq!(state.row_data_range().start, 2);
    assert_eq!(row_number(&state, 2), Some(0));
    assert_eq!(row_number(&state, 3), Some(1));

    // One row up from the bottom, only one of the two rows below exists.
    t.t().scroll_viewport(ScrollViewport::Bottom);
    t.t().scroll_viewport(ScrollViewport::Delta(-1));
    state.update(t.t());
    assert_eq!(state.overscan, overscan(3, 1));
    assert_eq!(state.row_data_range().end, 14);
    assert_eq!(state.row_data.len(), 15);
}

// "overscan request change forces redraw"
#[test]
fn overscan_request_change_forces_redraw() {
    let mut t = Term::new(10, 10);
    t.numbered_lines(50);
    let mut state = t.state();
    state.clean();
    state.update(t.t());
    assert_eq!(state.dirty, Dirty::False);

    state.overscan_request = overscan(4, 1);
    state.update(t.t());
    assert_eq!(state.dirty, Dirty::Full);
    assert_eq!(state.row_data.len(), 15);
    assert_eq!(state.viewport_start(), 4);
    assert_eq!(row_number(&state, 4), Some(41));

    state.clean();
    state.overscan_request = overscan(0, 0);
    state.update(t.t());
    assert_eq!(state.dirty, Dirty::Full);
    assert_eq!(state.row_data.len(), 10);
    assert_eq!(row_number(&state, 0), Some(41));
}

fn ids(state: &RenderState) -> Vec<RowId> {
    let range = state.row_data_range();
    state.row_data[range].iter().map(Row::id).collect()
}

// "overscan row ids stable"
#[test]
fn overscan_row_ids_stable() {
    let mut t = Term::new(10, 10);
    t.numbered_lines(50);
    let mut state = RenderState::new();
    state.overscan_request = overscan(3, 2);
    state.update(t.t());
    let before = ids(&state);
    assert_eq!(before.len(), 13);
    let distinct: std::collections::HashSet<_> = before.iter().collect();
    assert_eq!(distinct.len(), 13);

    // Another line moves every row up by one, and the top one out.
    t.numbered_lines(1);
    state.update(t.t());
    assert_eq!(ids(&state)[..12], before[1..]);

    // Scrolling up by one brings them back, with one more row below.
    t.t().scroll_viewport(ScrollViewport::Delta(-1));
    state.update(t.t());
    assert_eq!(state.row_data_range(), 0..14);
    assert_eq!(ids(&state)[..13], before);
}

/// Scroll a region in place between two updates. Returns the row IDs before and after.
fn in_place_rewrite() -> [Vec<RowId>; 2] {
    let mut t = Term::new(10, 5);
    // The alternate screen has no scrollback, so scrolling a region moves its rows in place.
    t.feed("\x1b[?1049h0\r\n1\r\n2\r\n3\r\n4\x1b[2;5r\x1b[5;2H");
    let mut state = RenderState::new();
    state.overscan_request = overscan(2, 2);
    state.update(t.t());
    assert_eq!(state.overscan, overscan(0, 0));
    let start = state.viewport_start();
    let numbers = |s: &RenderState| (0..5).map(|i| row_number(s, start + i)).collect::<Vec<_>>();
    let (old_ids, old_numbers) = (ids(&state), numbers(&state));
    state.clean();

    t.feed("\r\n5");
    state.update(t.t());
    assert_ne!(state.dirty, Dirty::False);
    let new_numbers = numbers(&state);
    assert_eq!(new_numbers, [0, 2, 3, 4, 5].map(Some));
    for i in 0..5 {
        let row = &state.row_data[start + i];
        // The same ID and no dirty flag mean the same contents, and a change sets the flag.
        assert!(old_numbers[i] == new_numbers[i] || row.dirty);
    }
    [old_ids, ids(&state)]
}

// "overscan row ids and dirty on in-place rewrite"
#[test]
fn overscan_row_dirty_on_in_place_rewrite() {
    in_place_rewrite();
}

// The end of the same test: moving rows in place makes a new page generation, so no ID survives.
#[test]
fn overscan_row_ids_on_in_place_rewrite() {
    let [before, after] = in_place_rewrite();
    assert!(before.iter().zip(&after).all(|(a, b)| a != b));
}

// "overscan cursor in overscan row"
#[test]
fn overscan_cursor_in_overscan_row() {
    let mut t = Term::new(10, 10);
    t.numbered_lines(50);
    let mut state = RenderState::new();
    state.overscan_request = overscan(0, 2);
    t.t().scroll_viewport(ScrollViewport::Delta(-1));
    state.update(t.t());
    assert_eq!(state.overscan.below, 1);
    assert_eq!(state.cursor.viewport, None);

    t.t().scroll_viewport(ScrollViewport::Bottom);
    state.update(t.t());
    assert_eq!(state.cursor.viewport.map(|v| (v.x, v.y)), Some((0, 9)));
}

// "overscan selection on overscan rows"
#[test]
fn overscan_selection_on_overscan_rows() {
    let mut t = Term::new(10, 10);
    t.numbered_lines(50);
    t.select((0, 8), (2, 9), false);
    let mut state = RenderState::new();
    state.overscan_request = overscan(0, 2);
    // The last active row is now below the viewport.
    t.t().scroll_viewport(ScrollViewport::Delta(-1));
    state.update(t.t());
    assert_eq!(state.overscan.below, 1);
    let selections = selections(&state);
    assert_eq!(selections[8..11], [None, Some([0, 9]), Some([0, 2])]);
}

/// Not upstream: the request can change at any time, also when no overscan rows exist.
#[test]
fn overscan_request_changes_between_updates() {
    let mut t = Term::new(10, 5);
    t.feed("0\r\n1\r\n2\r\n3\r\n4");
    let mut state = RenderState::new();
    state.overscan_request = overscan(2, 0);
    state.update(t.t());

    // Before the next update there may be no rows at the new position.
    state.overscan_request = overscan(100, 0);
    assert!(state.row_data_range().is_empty());
    state.update_highlights_flattened(0, &[]);
    state.string(&mut String::new(), None);
    assert_eq!(state.link_cells(t.t(), Coordinate::default()), []);

    // As many rows as before, but the viewport starts elsewhere.
    state.overscan_request = overscan(0, 2);
    state.update(t.t());
    let numbers: Vec<_> = (0..5).map(|i| row_number(&state, i)).collect();
    assert_eq!(numbers, [0, 1, 2, 3, 4].map(Some));
}

/// Not upstream: a state can be reused for another terminal, whose rows may be at the same
/// addresses and not be dirty.
#[test]
fn another_terminal_redraws() {
    let mut state = RenderState::new();
    for text in ["a", "b", "c", "d"] {
        let mut t = Term::new(10, 3);
        t.feed(text);
        // Clear the terminal's dirty flags.
        t.state();
        state.clean();
        state.update(t.t());
        assert_eq!(state.dirty, Dirty::Full);
        assert_same(&state, &t.state());
    }
}

/// Not upstream: `row_data` is public, so a caller can put any row there.
#[test]
fn replaced_rows_do_not_panic() {
    let row = |cols, text: &str| {
        let mut t = Term::new(cols, 5);
        t.feed(text);
        t.state().row_data[0].clone()
    };
    let mut t = Term::new(10, 5);
    t.feed("0\r\n1\r\n2\r\n3\r\n4");
    let mut state = t.state();
    // A row whose page is gone.
    state.row_data[2] = row(10, "old");
    t.select((0, 0), (3, 4), false);
    t.t().screen_mut().dirty = Default::default();
    t.feed("x");
    state.update(t.t());
    assert_eq!(selections(&state)[2], Some([0, 9]));

    // A shorter row, while a style waits to be applied.
    t.feed("\x1b[H\x1b[1mbold text");
    state.begin_update(t.t());
    state.row_data[0] = row(2, "");
    state.end_update();
}

/// Port of the `placements_generation` tests for rows without a placement to draw.
#[test]
fn placements_generation_changes_with_placeholder_rows() {
    let mut t = Term::new(10, 5);
    t.feed("text");
    let mut state = t.state();
    assert_eq!(state.image_placements_generation(), 0);

    let mut last = 0;
    let mut changed = |t: &mut Term| {
        state.update(t.t());
        std::mem::replace(&mut last, state.image_placements_generation()) != last
    };
    t.feed("\x1b[3;1H\u{10EEEE}\u{0305}\u{0305}");
    assert!(changed(&mut t), "added");
    assert!(!changed(&mut t), "nothing");
    t.feed("\x1b[5;1Hx");
    // The cursor left the placeholder row, which marked it dirty.
    changed(&mut t);
    t.feed("y");
    assert!(!changed(&mut t), "another row");
    t.t().resize(12, 5);
    assert!(changed(&mut t), "resized");
    t.feed("\x1b[3;1H\x1b[2K");
    assert!(changed(&mut t), "removed");
    t.feed("x");
    assert!(!changed(&mut t), "none left");
}

/// Runs that end inside a group, on its edge, and in the cells after the last whole group.
#[test]
fn style_runs_end_anywhere() {
    for len in 1..=20 {
        for end in 1..=len {
            let mut cells = vec![page::Cell::init(u32::from('a')); len];
            for cell in &mut cells {
                cell.set_style_id(3);
            }
            // Only the style ID ends a run.
            cells[end - 1].set_wide(Wide::Wide);
            if let Some(cell) = cells.get_mut(end) {
                cell.set_style_id(4);
            }
            assert_eq!(style_run_len(&cells), end, "{len} cells");
        }
    }
}
