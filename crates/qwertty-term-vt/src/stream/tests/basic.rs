//! End-to-end stream_terminal.zig tests at vt-1.1.0.

use super::{Mode, Stream, TerminalHandler, term};
use crate::color::Rgb;
use crate::page::style::{Color, Underline};
use crate::point::Point;
use crate::terminal::ScreenKey;

fn cursor(s: &Stream<TerminalHandler>) -> (u16, u16) {
    let cursor = &s.handler.terminal.screen().cursor;
    (cursor.x, cursor.y)
}

#[test]
fn basic_print() {
    let mut s = term(10, 10);
    s.feed(b"Hello");
    assert_eq!(cursor(&s), (5, 0));
    assert_eq!(s.handler.terminal.plain_string(), "Hello");
}

#[test]
fn cursor_movement() {
    let mut s = term(10, 10);
    s.feed(b"Hello\x1b[1;1H");
    assert_eq!(cursor(&s), (0, 0));
    s.feed(b"\x1b[2;3H");
    assert_eq!(cursor(&s), (2, 1));
}

#[test]
fn erase_operations() {
    let mut s = term(20, 10);
    s.feed(b"Hello World");
    assert_eq!(cursor(&s), (11, 0));
    s.feed(b"\x1b[1;6H\x1b[K");
    assert_eq!(s.handler.terminal.plain_string(), "Hello");
}

#[test]
fn tabs() {
    let mut s = term(80, 10);
    s.feed(b"A\tB");
    assert_eq!(cursor(&s), (9, 0));
    assert_eq!(s.handler.terminal.plain_string(), "A       B");
}

#[test]
fn wraparound_mode() {
    let mut s = term(80, 24);
    assert!(s.handler.terminal.modes.get(Mode::Wraparound));
    s.feed(b"\x1b[?7l");
    assert!(!s.handler.terminal.modes.get(Mode::Wraparound));
    s.feed(b"\x1b[?7h");
    assert!(s.handler.terminal.modes.get(Mode::Wraparound));
}

#[test]
fn scrolling_regions() {
    let mut s = term(80, 24);
    s.feed(b"\x1b[5;20r");
    let region = &s.handler.terminal.scrolling_region;
    assert_eq!((region.top, region.bottom), (4, 19));
    assert_eq!((region.left, region.right), (0, 79));
}

#[test]
fn dec_special_graphics() {
    let mut s = term(80, 24);
    s.feed(b"\x1b(0");
    s.feed(b"\x60");
    assert_eq!(s.handler.terminal.plain_string(), "◆");
}

#[test]
fn alt_screen() {
    let mut s = term(10, 5);
    s.feed(b"Primary");
    assert_eq!(s.handler.terminal.screens.active_key(), ScreenKey::Primary);
    s.feed(b"\x1b[?1049h");
    assert_eq!(
        s.handler.terminal.screens.active_key(),
        ScreenKey::Alternate
    );
    s.feed(b"Alt\x1b[?1049l");
    assert_eq!(s.handler.terminal.screens.active_key(), ScreenKey::Primary);
    assert_eq!(s.handler.terminal.plain_string(), "Primary");
}

#[test]
fn cursor_save_and_restore() {
    let mut s = term(80, 24);
    s.feed(b"\x1b[10;15H");
    assert_eq!(cursor(&s), (14, 9));
    s.feed(b"\x1b7\x1b[1;1H");
    assert_eq!(cursor(&s), (0, 0));
    s.feed(b"\x1b8");
    assert_eq!(cursor(&s), (14, 9));
}

#[test]
fn bold_attributes() {
    let mut s = term(80, 24);
    s.feed(b"\x1b[1mBold");
    assert!(s.handler.terminal.screen().cursor.style.flags.bold);
    s.feed(b"\x1b[0m");
    assert!(!s.handler.terminal.screen().cursor.style.flags.bold);
    assert_eq!(s.handler.terminal.plain_string(), "Bold");
}

#[test]
fn sgr_with_several_attributes_interns_one_style() {
    let mut s = term(80, 24);
    let style_count = |s: &Stream<TerminalHandler>| {
        // SAFETY: the tracked cursor pins its page through this read.
        unsafe {
            (*s.handler.terminal.screen().cursor_page())
                .styles()
                .count()
        }
    };
    s.feed(b"\x1b[31mA");
    assert_eq!(style_count(&s), 1);

    let sequence = b"\x1b[0;1;3;4;38;2;10;20;30;48;5;200m";
    s.feed(sequence);
    s.feed(b"BC");
    assert_eq!(style_count(&s), 2);
    let screen = s.handler.terminal.screen();
    let id = screen.cursor.style_id;
    let style = screen.cursor.style;
    assert!(style.flags.bold && style.flags.italic);
    assert_eq!(style.flags.underline, Underline::Single);
    assert_eq!(style.fg_color, Color::Rgb(Rgb::new(10, 20, 30)));
    assert_eq!(style.bg_color, Color::Palette(200));
    for x in 0..3 {
        let cell = screen.pages.get_cell(Point::active(x, 0)).unwrap();
        // SAFETY: the cells are on the cursor's current row, and no mutation
        // can invalidate their page or its style table while we inspect it.
        let cell_id = unsafe { (*cell.cell).style_id() };
        assert_ne!(cell_id, 0);
        // SAFETY: this non-default style is held by the cell above.
        let stored = unsafe { *(*screen.cursor_page()).style_by_id(cell_id) };
        if x == 0 {
            assert_ne!(cell_id, id);
            assert_eq!(stored.fg_color, Color::Palette(1));
        } else {
            assert_eq!(cell_id, id);
            assert_eq!(stored, style);
        }
    }

    s.feed(sequence);
    assert_eq!(s.handler.terminal.screen().cursor.style_id, id);
    assert_eq!(style_count(&s), 2);
    s.feed(b"\x1b[1;0m");
    assert_eq!(s.handler.terminal.screen().cursor.style_id, 0);
    assert_eq!(style_count(&s), 2);
}

#[test]
fn decaln_screen_alignment() {
    let mut s = term(10, 3);
    s.feed(b"\x1b#8");
    assert_eq!(
        s.handler.terminal.plain_string(),
        "EEEEEEEEEE\nEEEEEEEEEE\nEEEEEEEEEE"
    );
    assert_eq!(cursor(&s), (0, 0));
}

#[test]
fn full_reset() {
    let mut s = term(80, 24);
    s.feed(b"Hello\x1b[10;20H\x1b[5;20r\x1b[?7l");
    s.feed(b"\x1bc");
    assert_eq!(cursor(&s), (0, 0));
    let t = &s.handler.terminal;
    assert_eq!((t.scrolling_region.top, t.scrolling_region.bottom), (0, 23));
    assert!(t.modes.get(Mode::Wraparound));
    assert_eq!(t.plain_string(), "");
}
