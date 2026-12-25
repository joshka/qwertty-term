//! Ports of the `Terminal.zig` inline tests that libghostty-vt 1.1.0 added.
//! Each test names its Zig original. Tests that existed before are in
//! `tests.rs`.

use super::*;
use crate::color::Rgb;
use crate::csi::EraseDisplay;
use crate::page::{Row, Wide};
use crate::point::Point;
use crate::sgr::Attribute;
use crate::stream::{CursorStyle as StreamCursorStyle, Stream, TerminalHandler};

pub(super) fn term(cols: CellCountInt, rows: CellCountInt) -> Terminal {
    Terminal::new(Options {
        cols,
        rows,
        ..Options::default()
    })
    .unwrap()
}

fn try_term(cols: CellCountInt, rows: CellCountInt) -> Result<Terminal, ResizeError> {
    Terminal::new(Options {
        cols,
        rows,
        ..Options::default()
    })
}

fn region(
    top: CellCountInt,
    bottom: CellCountInt,
    left: CellCountInt,
    right: CellCountInt,
) -> ScrollingRegion {
    ScrollingRegion {
        top,
        bottom,
        left,
        right,
    }
}

fn resize_px(cols: CellCountInt, rows: CellCountInt, width: u32, height: u32) -> TerminalResize {
    TerminalResize {
        cols,
        rows,
        cell_size_px: Some(CellSize { width, height }),
    }
}

/// Feed VT bytes to the terminal, as `t.vtStream().nextSlice(...)` does.
pub(super) fn vt_write(t: &mut Terminal, bytes: &str) {
    let mut stream = Stream::new(TerminalHandler::new(std::mem::replace(t, term(1, 1))));
    stream.feed(bytes.as_bytes());
    *t = std::mem::replace(&mut stream.handler.terminal, term(1, 1));
}

/// A copy of the cell and row at a point.
pub(super) struct At {
    pub(super) cell: Cell,
    pub(super) row: Row,
}

pub(super) fn at(t: &Terminal, pt: Point) -> At {
    let found = t.screen().pages.get_cell(pt).unwrap();
    // SAFETY: `get_cell` returns live pointers and nothing has run since.
    unsafe {
        At {
            cell: *found.cell,
            row: *found.row,
        }
    }
}

// Zig: "Terminal: resize resets synchronized output".
#[test]
fn resize_resets_synchronized_output() {
    let mut t = term(10, 5);

    t.modes.set(Mode::SynchronizedOutput, true);
    t.resize(10, 5);
    assert!(!t.modes.get(Mode::SynchronizedOutput));
}

// Zig: "Terminal: resize rejects zero dimensions before mutation".
#[test]
fn resize_rejects_zero_dimensions_before_mutation() {
    let mut t = term(10, 5);

    t.width_px = 100;
    t.height_px = 100;
    t.flags.dirty.clear = false;

    assert_eq!(
        t.resize_with(resize_px(0, 5, 9, 18)),
        Err(ResizeError::InvalidValue)
    );
    assert_eq!(
        t.resize_with(resize_px(10, 0, 9, 18)),
        Err(ResizeError::InvalidValue)
    );

    assert_eq!(t.cols, 10);
    assert_eq!(t.rows, 5);
    assert_eq!(t.width_px, 100);
    assert_eq!(t.height_px, 100);
    assert!(!t.flags.dirty.clear);
}

// Zig: "Terminal: init rejects zero dimensions".
#[test]
fn init_rejects_zero_dimensions() {
    assert!(matches!(try_term(0, 5), Err(ResizeError::InvalidValue)));
    assert!(matches!(try_term(10, 0), Err(ResizeError::InvalidValue)));
}

// Zig: "Terminal: resize preserves pixel dimensions when omitted".
#[test]
fn resize_preserves_pixel_dimensions_when_omitted() {
    let mut t = term(10, 5);

    t.width_px = 90;
    t.height_px = 90;
    t.resize(20, 10);

    assert_eq!(t.width_px, 90);
    assert_eq!(t.height_px, 90);
}

// Zig: "Terminal: resize updates pixels without changing cell dimensions".
#[test]
fn resize_updates_pixels_without_changing_cell_dimensions() {
    let mut t = term(10, 5);

    t.resize_with(resize_px(10, 5, 9, 18)).unwrap();

    assert_eq!(t.width_px, 90);
    assert_eq!(t.height_px, 90);
}

// Zig: "Terminal: resize pixel dimensions saturate".
#[test]
fn resize_pixel_dimensions_saturate() {
    let mut t = term(2, 3);

    t.resize_with(resize_px(2, 3, u32::MAX, u32::MAX)).unwrap();

    assert_eq!(t.width_px, u32::MAX);
    assert_eq!(t.height_px, u32::MAX);
}

// Zig: "Terminal: setCursorRow and setCursorCol in origin mode".
#[test]
fn set_cursor_row_and_set_cursor_col_in_origin_mode() {
    let mut t = term(10, 10);

    t.scrolling_region = region(2, 7, 3, 8);
    t.modes.set(Mode::Origin, true);
    t.set_cursor_pos(2, 2);

    // Only the requested coordinate changes, relative to the margins.
    t.set_cursor_col(1);
    assert_eq!(t.screen().cursor.x, 3);
    assert_eq!(t.screen().cursor.y, 3);

    t.set_cursor_row(1);
    assert_eq!(t.screen().cursor.x, 3);
    assert_eq!(t.screen().cursor.y, 2);
}

// Zig: "Terminal: cursorRowRelative and cursorColRelative in origin mode".
#[test]
fn cursor_row_relative_and_cursor_col_relative_in_origin_mode() {
    let mut t = term(10, 10);

    t.scrolling_region = region(2, 7, 3, 8);
    t.modes.set(Mode::Origin, true);
    t.set_cursor_pos(2, 2);

    t.cursor_col_relative(2);
    assert_eq!(t.screen().cursor.x, 6);
    assert_eq!(t.screen().cursor.y, 3);

    t.cursor_row_relative(2);
    assert_eq!(t.screen().cursor.x, 6);
    assert_eq!(t.screen().cursor.y, 5);

    // Large moves stop at the edges of the scrolling region.
    t.cursor_col_relative(100);
    t.cursor_row_relative(100);
    assert_eq!(t.screen().cursor.x, 8);
    assert_eq!(t.screen().cursor.y, 7);
}

// Zig: "Terminal: cursorRowRelative and cursorColRelative stop at screen edge".
#[test]
fn cursor_row_relative_and_cursor_col_relative_stop_at_screen_edge() {
    let mut t = term(10, 10);

    t.set_cursor_pos(3, 4);
    t.cursor_col_relative(2);
    t.cursor_row_relative(1);
    assert_eq!(t.screen().cursor.x, 5);
    assert_eq!(t.screen().cursor.y, 3);

    t.cursor_col_relative(usize::MAX);
    t.cursor_row_relative(usize::MAX);
    assert_eq!(t.screen().cursor.x, 9);
    assert_eq!(t.screen().cursor.y, 9);
}

// Zig: "Terminal: print wide codepoint in a charset prints it unmapped".
#[test]
fn print_wide_codepoint_in_a_charset_prints_it_unmapped() {
    let mut t = term(10, 2);

    // The charset has no such codepoint, so it prints as it is, two
    // columns wide, and the characters after it are mapped again.
    t.configure_charset(Slots::G0, Charset::DecSpecial);
    t.print('`' as u32);
    t.print(0x1F600);
    t.print('a' as u32);
    assert_eq!(t.screen().cursor.x, 4);
    let cell = at(&t, Point::screen(1, 0)).cell;
    assert_eq!(cell.codepoint(), 0x1F600);
    assert_eq!(cell.wide(), Wide::Wide);
    assert_eq!(t.plain_string(), "◆😀▒");
}

// Zig: "Terminal: print single shift is used up by a combining character".
#[test]
fn print_single_shift_is_used_up_by_a_combining_character() {
    // As in xterm, the single shift applies to the combining mark, the next
    // character printed, whether or not it clusters with the one before.
    for cluster in [false, true] {
        let mut t = term(10, 2);
        t.modes.set(Mode::GraphemeCluster, cluster);

        t.configure_charset(Slots::G2, Charset::British);
        t.print('#' as u32);
        t.invoke_charset(ActiveSlot::Gl, Slots::G2, true);
        t.print(0x0301);
        assert_eq!(t.screen().charset.single_shift, None);
        t.print('#' as u32);

        assert_eq!(t.screen().cursor.x, 2);
        let cell = at(&t, Point::screen(1, 0)).cell;
        assert_eq!(cell.codepoint(), '#' as u32);
    }
}

// Zig: "Terminal: VS16 moving a character to the next line keeps it unmapped".
#[test]
fn vs16_moving_a_character_to_the_next_line_keeps_it_unmapped() {
    let mut t = term(3, 5);

    // The '#' is printed with ASCII in the last column. VS16 widens it after
    // the British set (which maps '#' to '£') is selected, which moves it to
    // the next line: it is the same character, not one to map again.
    t.modes.set(Mode::GraphemeCluster, true);
    t.cursor_right(2);
    t.print('#' as u32);
    t.configure_charset(Slots::G0, Charset::British);
    t.print(0xFE0F);

    let cell = at(&t, Point::screen(0, 1)).cell;
    assert_eq!(cell.codepoint(), '#' as u32);
    assert_eq!(cell.wide(), Wide::Wide);
}

// Zig: "Terminal: print with wraparound disabled clears pending wrap after CBT".
#[test]
fn print_with_wraparound_disabled_clears_pending_wrap_after_cbt() {
    for wrap_on_fill in [true, false] {
        let mut t = term(6, 2);

        t.modes.set(Mode::Wraparound, wrap_on_fill);
        t.print_string("abcdef");
        t.modes.set(Mode::Wraparound, false);
        // CBT preserves pending wrap even though the cursor leaves the margin.
        t.horizontal_tab_back();
        assert!(t.screen().cursor.pending_wrap);
        t.print('x' as u32);
        assert!(!t.screen().cursor.pending_wrap);

        t.modes.set(Mode::Wraparound, true);
        t.print('y' as u32);
        assert_eq!(t.screen().cursor.y, 0);
        assert_eq!(t.screen().cursor.x, 2);

        assert_eq!(t.plain_string(), "xycdef");
    }
}

// Zig: "Terminal: print wide after pending wrap from outside right margin".
#[test]
fn print_wide_after_pending_wrap_from_outside_right_margin() {
    // A cursor right of the right margin prints up to the screen edge,
    // but once it wraps to the left margin the right margin applies
    // again, so a wide char that fills the margin sets a pending wrap.
    let mut t = term(5, 3);

    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 2);
    t.set_cursor_pos(1, 4);
    t.print(' ' as u32);
    t.print(' ' as u32);
    assert_eq!(t.screen().cursor.x, 4);
    assert!(t.screen().cursor.pending_wrap);

    t.print(0x1F1E6);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.screen().cursor.x, 1);
    assert!(t.screen().cursor.pending_wrap);

    // The next char wraps within the margins.
    t.print('X' as u32);
    assert_eq!(t.screen().cursor.y, 2);
    assert_eq!(t.screen().cursor.x, 1);
    assert_eq!(t.plain_string(), "     \n\u{1F1E6}\nX");
}

// Zig: "Terminal: print narrow after pending wrap from outside right margin".
#[test]
fn print_narrow_after_pending_wrap_from_outside_right_margin() {
    let mut t = term(5, 3);

    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 2);
    t.set_cursor_pos(1, 5);
    t.print('A' as u32);
    assert!(t.screen().cursor.pending_wrap);

    t.print('B' as u32);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.screen().cursor.x, 1);
    assert!(!t.screen().cursor.pending_wrap);

    t.print('C' as u32);
    assert_eq!(t.screen().cursor.x, 1);
    assert!(t.screen().cursor.pending_wrap);

    t.print('D' as u32);
    assert_eq!(t.screen().cursor.y, 2);
    assert_eq!(t.screen().cursor.x, 1);
    assert_eq!(t.plain_string(), "    A\nBC\nD");
}

// Zig: "Terminal: print wide wrapping from outside right margin lands on margin".
#[test]
fn print_wide_wrapping_from_outside_right_margin_lands_on_margin() {
    // No pending wrap: the wide char doesn't fit in the last screen
    // column, so it wraps itself and fills the two-column margin.
    let mut t = term(5, 3);

    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 2);
    t.set_cursor_pos(1, 5);
    t.print(0x1F1E6);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.screen().cursor.x, 1);
    assert!(t.screen().cursor.pending_wrap);

    {
        let list_cell = at(&t, Point::screen(4, 0));
        assert_eq!(list_cell.cell.wide(), Wide::SpacerHead);
        assert!(list_cell.row.wrap());
    }
}

// Zig: "Terminal: print grapheme widened at outside right margin wraps onto margin".
#[test]
fn print_grapheme_widened_at_outside_right_margin_wraps_onto_margin() {
    // Mode 2027: VS16 widens a narrow emoji in the last screen column,
    // which must move to the next row and then fill the margin.
    let mut t = term(5, 3);

    t.modes.set(Mode::GraphemeCluster, true);
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 2);
    t.set_cursor_pos(1, 5);
    t.print(0x261D);
    assert!(t.screen().cursor.pending_wrap);
    t.print(0xFE0F);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.screen().cursor.x, 1);
    assert!(t.screen().cursor.pending_wrap);

    {
        let list_cell = at(&t, Point::screen(0, 1));
        assert_eq!(list_cell.cell.codepoint(), 0x261D);
        assert_eq!(list_cell.cell.wide(), Wide::Wide);
    }
}

// Zig: "Terminal: cursorLeft stops at left margin".
#[test]
fn cursor_left_stops_at_left_margin() {
    let mut t = term(5, 5);

    t.scrolling_region.left = 2;
    t.set_cursor_pos(1, 4);
    t.cursor_left(100);
    t.print('X' as u32);

    assert_eq!(t.plain_string(), "  X");
}

// Zig: "Terminal: cursorLeft left of left margin".
#[test]
fn cursor_left_left_of_left_margin() {
    let mut t = term(5, 5);

    t.scrolling_region.left = 3;
    t.set_cursor_pos(1, 3);
    t.cursor_left(100);
    t.print('X' as u32);

    assert_eq!(t.plain_string(), "X");
}

// Zig: "Terminal: backspace at left margin".
#[test]
fn backspace_at_left_margin() {
    let mut t = term(5, 5);

    t.scrolling_region.left = 2;
    t.set_cursor_pos(1, 3);
    t.backspace();
    t.print('X' as u32);

    assert_eq!(t.plain_string(), "  X");
}

// Zig: "Terminal: cursorLeft reverse wrap with pending wrap above top margin".
#[test]
fn cursor_left_reverse_wrap_with_pending_wrap_above_top_margin() {
    let mut t = term(5, 5);

    t.modes.set(Mode::Wraparound, true);
    t.modes.set(Mode::ReverseWrap, true);
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 2);
    for c in "AB".chars() {
        t.print(c as u32);
    }
    t.save_cursor();

    // Restore pending wrap at the left margin, above the top margin.
    t.set_left_and_right_margin(2, 5);
    t.set_top_and_bottom_margin(3, 5);
    t.restore_cursor();
    assert!(t.screen().cursor.pending_wrap);

    t.cursor_left(1);
    assert!(!t.screen().cursor.pending_wrap);
    assert_eq!(t.screen().cursor.x, 1);
    assert_eq!(t.screen().cursor.y, 0);
    t.print('X' as u32);

    assert_eq!(t.plain_string(), "AX");
}

// Zig: "Terminal: insertColumns".
#[test]
fn insert_columns() {
    let mut t = term(8, 3);

    t.print_string("abcdefg\nABCDEFG\nzyxwvut");
    t.set_cursor_pos(2, 2);
    t.insert_columns(2);

    assert_eq!(t.screen().cursor.x, 1);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.plain_string(), "a  bcdef\nA  BCDEF\nz  yxwvu");
}

// Zig: "Terminal: insertColumns with margins".
#[test]
fn insert_columns_with_margins() {
    let mut t = term(8, 4);

    t.print_string("abcdefg\nABCDEFG\nzyxwvut\nZYXWVUT");
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(2, 5);
    t.set_top_and_bottom_margin(2, 3);
    t.set_cursor_pos(2, 3);
    t.insert_columns(1);

    assert_eq!(t.plain_string(), "abcdefg\nAB CDFG\nzy xwut\nZYXWVUT");
}

// Zig: "Terminal: insertColumns outside scrolling region".
#[test]
fn insert_columns_outside_scrolling_region() {
    let mut t = term(8, 4);

    t.print_string("abcdefg\nABCDEFG");
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(2, 5);
    t.set_cursor_pos(1, 1);
    t.insert_columns(10);
    t.set_top_and_bottom_margin(3, 4);
    t.set_cursor_pos(1, 3);
    t.insert_columns(10);

    assert_eq!(t.plain_string(), "abcdefg\nABCDEFG");
}

// Zig: "Terminal: deleteColumns".
#[test]
fn delete_columns() {
    let mut t = term(8, 3);

    t.print_string("abcdefg\nABCDEFG\nzyxwvut");
    t.set_cursor_pos(2, 2);
    t.delete_columns(2);

    assert_eq!(t.screen().cursor.x, 1);
    assert_eq!(t.screen().cursor.y, 1);
    assert_eq!(t.plain_string(), "adefg\nADEFG\nzwvut");
}

// Zig: "Terminal: deleteColumns with margins".
#[test]
fn delete_columns_with_margins() {
    let mut t = term(8, 4);

    t.print_string("abcdefg\nABCDEFG\nzyxwvut\nZYXWVUT");
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(2, 5);
    t.set_top_and_bottom_margin(2, 3);
    t.set_cursor_pos(2, 3);
    t.delete_columns(99);

    assert_eq!(t.plain_string(), "abcdefg\nAB   FG\nzy   ut\nZYXWVUT");
}

// Zig: "Terminal: backIndex moves cursor left".
#[test]
fn back_index_moves_cursor_left() {
    let mut t = term(8, 3);

    t.set_cursor_pos(2, 5);
    t.back_index();
    assert_eq!(t.screen().cursor.x, 3);
    assert_eq!(t.screen().cursor.y, 1);

    // Left of the left margin it still moves, but stops at the screen edge.
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(3, 5);
    t.set_cursor_pos(1, 2);
    t.back_index();
    assert_eq!(t.screen().cursor.x, 0);
    t.back_index();
    assert_eq!(t.screen().cursor.x, 0);
}

// Zig: "Terminal: backIndex scrolls at left margin".
#[test]
fn back_index_scrolls_at_left_margin() {
    let mut t = term(8, 5);

    t.print_string(" abcde\n fghij\n klmno\n pqrst\n uvwxy");
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(3, 5);
    t.set_top_and_bottom_margin(2, 4);
    t.set_cursor_pos(3, 3);
    t.back_index();

    assert_eq!(t.screen().cursor.x, 2);
    assert_eq!(t.screen().cursor.y, 2);
    assert_eq!(t.plain_string(), " abcde\n f ghj\n k lmo\n p qrt\n uvwxy");
}

// Zig: "Terminal: forwardIndex moves cursor right".
#[test]
fn forward_index_moves_cursor_right() {
    let mut t = term(8, 3);

    t.set_cursor_pos(2, 5);
    t.forward_index();
    assert_eq!(t.screen().cursor.x, 5);
    assert_eq!(t.screen().cursor.y, 1);

    // Right of the right margin it still moves, but stops at the screen edge.
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(3, 5);
    t.set_cursor_pos(1, 7);
    t.forward_index();
    assert_eq!(t.screen().cursor.x, 7);
    t.forward_index();
    assert_eq!(t.screen().cursor.x, 7);
}

// Zig: "Terminal: forwardIndex scrolls at right margin".
#[test]
fn forward_index_scrolls_at_right_margin() {
    let mut t = term(8, 5);

    t.print_string(" abcde\n fghij\n klmno\n pqrst\n uvwxy");
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(3, 5);
    t.set_top_and_bottom_margin(2, 4);
    t.set_cursor_pos(3, 5);
    t.forward_index();

    assert_eq!(t.screen().cursor.x, 4);
    assert_eq!(t.screen().cursor.y, 2);
    assert_eq!(t.plain_string(), " abcde\n fhi j\n kmn o\n prs t\n uvwxy");
}

// Zig: "Terminal: forwardIndex scrolls whole screen at right edge".
#[test]
fn forward_index_scrolls_whole_screen_at_right_edge() {
    let mut t = term(4, 2);

    t.print_string("abcd");
    assert!(t.screen().cursor.pending_wrap);
    t.forward_index();

    assert!(!t.screen().cursor.pending_wrap);
    assert_eq!(t.screen().cursor.x, 3);
    assert_eq!(t.plain_string(), "bcd");
}

// Zig: "Terminal: printSlice charset single shift and repeat".
#[test]
fn print_slice_charset_single_shift_and_repeat() {
    let mut t = term(10, 2);

    t.configure_charset(Slots::G0, Charset::DecSpecial);
    t.configure_charset(Slots::G2, Charset::British);
    t.invoke_charset(ActiveSlot::Gl, Slots::G2, true);
    t.print_slice(&['#' as u32, 'q' as u32]);
    assert_eq!(t.screen().charset.single_shift, None);
    t.print_repeat(2);

    // REP uses the original byte with the current charset.
    t.configure_charset(Slots::G0, Charset::Ascii);
    t.print_repeat(2);
    assert_eq!(t.plain_string(), "£───qq");
}

// Zig: "Terminal: modifyOtherKeysReport".
#[test]
fn modify_other_keys_report() {
    let mut t = term(5, 5);

    // Default (mode 1): Ghostty always encodes ambiguous keys in the
    // numeric form, so the floor is 1.
    assert_eq!(t.modify_other_keys_report(), ">4;1m");

    // Mode 2.
    t.flags.modify_other_keys_2 = true;
    assert_eq!(t.modify_other_keys_report(), ">4;2m");

    // Back to mode 1.
    t.flags.modify_other_keys_2 = false;
    assert_eq!(t.modify_other_keys_report(), ">4;1m");
}

// Zig: "Terminal: cursor defaults update current default cursor".
#[test]
fn cursor_defaults_update_current_default_cursor() {
    let mut t = Terminal::new(Options {
        cols: 10,
        rows: 10,
        default_cursor_style: CursorStyle::Bar,
        default_cursor_blink: Some(true),
        ..Options::default()
    })
    .unwrap();

    // Initialization applies the configured defaults.
    assert!(t.cursor.is_default);
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Bar);
    assert!(t.modes.get(Mode::CursorBlinking));

    // Configuration changes are immediately visible while the cursor still
    // follows its defaults.
    t.set_default_cursor_style(CursorStyle::Underline);
    t.set_default_cursor_blink(Some(false));
    assert!(t.cursor.is_default);
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Underline);
    assert!(!t.modes.get(Mode::CursorBlinking));

    // Null restores the terminal emulator's blinking default.
    t.set_default_cursor_blink(None);
    assert!(t.modes.get(Mode::CursorBlinking));
}

// Zig: "Terminal: cursor defaults do not override explicit cursor".
#[test]
fn cursor_defaults_do_not_override_explicit_cursor() {
    let mut t = term(10, 10);

    t.set_cursor_style(StreamCursorStyle::BlinkingBar);
    assert!(!t.cursor.is_default);
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Bar);
    assert!(t.modes.get(Mode::CursorBlinking));

    // New defaults are retained without replacing the explicit appearance.
    t.set_default_cursor_style(CursorStyle::Underline);
    t.set_default_cursor_blink(Some(false));
    assert_eq!(t.cursor.default_style, CursorStyle::Underline);
    assert_eq!(t.cursor.default_blink, Some(false));
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Bar);
    assert!(t.modes.get(Mode::CursorBlinking));

    // Selecting the default applies the values that changed above.
    t.set_cursor_style(StreamCursorStyle::Default);
    assert!(t.cursor.is_default);
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Underline);
    assert!(!t.modes.get(Mode::CursorBlinking));

    // A full reset also leaves the cursor on the configured defaults.
    t.set_cursor_style(StreamCursorStyle::SteadyBlock);
    t.full_reset();
    assert!(t.cursor.is_default);
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Underline);
    assert!(!t.modes.get(Mode::CursorBlinking));
}

// Zig: "Terminal: default xt checksum survives resets".
#[test]
fn default_xt_checksum_survives_resets() {
    let mut t = Terminal::new(Options {
        cols: 10,
        rows: 10,
        default_xt_checksum: 1,
        ..Options::default()
    })
    .unwrap();
    assert_eq!(t.flags.xt_checksum, 1);

    t.flags.xt_checksum = 16;
    t.full_reset();
    assert_eq!(t.flags.xt_checksum, 1);

    t.set_default_xt_checksum(4);
    assert_eq!(t.flags.xt_checksum, 4);
    t.full_reset();
    assert_eq!(t.flags.xt_checksum, 4);

    t.flags.xt_checksum = 16;
    t.soft_reset();
    assert_eq!(t.flags.xt_checksum, 4);
}

// Zig: "Terminal: softReset modes".
#[test]
fn soft_reset_modes() {
    let mut t = term(10, 10);

    t.modes.set(Mode::Insert, true);
    t.modes.set(Mode::Origin, true);
    t.modes.set(Mode::Wraparound, false);
    t.modes.set(Mode::ReverseWrap, true);
    t.modes.set(Mode::CursorVisible, false);
    t.modes.set(Mode::CursorKeys, true);
    t.modes.set(Mode::KeypadKeys, true);
    t.modes.set(Mode::BracketedPaste, true);
    t.soft_reset();

    assert!(!t.modes.get(Mode::Insert));
    assert!(!t.modes.get(Mode::Origin));
    assert!(t.modes.get(Mode::Wraparound));
    assert!(!t.modes.get(Mode::ReverseWrap));
    assert!(t.modes.get(Mode::CursorVisible));
    assert!(!t.modes.get(Mode::CursorKeys));
    assert!(!t.modes.get(Mode::KeypadKeys));

    // Modes DECSTR doesn't cover are left alone.
    assert!(t.modes.get(Mode::BracketedPaste));
}

// Zig: "Terminal: softReset margins".
#[test]
fn soft_reset_margins() {
    let mut t = term(10, 10);

    t.set_top_and_bottom_margin(3, 4);
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(5, 6);
    t.soft_reset();

    assert!(!t.modes.get(Mode::EnableLeftAndRightMargin));
    assert_eq!(t.scrolling_region, region(0, 9, 0, 9));
}

// Zig: "Terminal: softReset keeps the cursor and screen".
#[test]
fn soft_reset_keeps_the_cursor_and_screen() {
    let mut t = term(10, 10);

    t.print_string("hello");
    t.set_cursor_pos(6, 5);
    t.soft_reset();

    assert_eq!(t.screen().cursor.x, 4);
    assert_eq!(t.screen().cursor.y, 5);

    assert_eq!(t.plain_string(), "hello");
}

// Zig: "Terminal: softReset saved cursor".
#[test]
fn soft_reset_saved_cursor() {
    let mut t = term(10, 10);

    t.set_cursor_pos(6, 5);
    t.set_attribute(Attribute::Bold);
    t.save_cursor();
    t.soft_reset();
    t.restore_cursor();

    assert_eq!(t.screen().cursor.x, 0);
    assert_eq!(t.screen().cursor.y, 0);
    assert!(!t.screen().cursor.style.flags.bold);
}

// Zig: "Terminal: softReset pen, protection, and charsets".
#[test]
fn soft_reset_pen_protection_and_charsets() {
    let mut t = term(10, 10);

    t.set_attribute(Attribute::Bold);
    t.set_protected_mode(ProtectedMode::Dec);
    t.configure_charset(Slots::G0, Charset::DecSpecial);
    t.soft_reset();

    assert_eq!(t.screen().cursor.style_id, 0);
    assert!(!t.screen().cursor.protected);
    assert_eq!(t.screen().charset.charsets.get(Slots::G0), Charset::Utf8);
}

// Zig: "Terminal: softReset ends ISO protection for erase".
#[test]
fn soft_reset_ends_iso_protection_for_erase() {
    let mut t = term(10, 10);

    t.set_protected_mode(ProtectedMode::Iso);
    t.print('A' as u32);
    t.set_protected_mode(ProtectedMode::Off);
    t.soft_reset();
    t.erase_display(EraseDisplay::Complete, false);

    assert_eq!(t.plain_string(), "");
}

// Zig: "Terminal: softReset status display and checksum".
#[test]
fn soft_reset_status_display_and_checksum() {
    let mut t = term(10, 10);

    t.status_display = StatusDisplay::StatusLine;
    t.flags.xt_checksum = 1;
    t.soft_reset();

    assert_eq!(t.status_display, StatusDisplay::Main);
    assert_eq!(t.flags.xt_checksum, 0);
}

// Zig: "Terminal: softReset palette".
#[test]
fn soft_reset_palette() {
    let mut t = term(10, 10);

    // Nothing changed, so nothing is redrawn.
    t.soft_reset();
    assert!(!t.flags.dirty.palette);

    let red = Rgb {
        r: 0xff,
        g: 0,
        b: 0,
    };
    t.colors.palette.set(1, red);
    t.colors.palette.set(200, red);
    t.soft_reset();

    assert!(t.flags.dirty.palette);
    assert_eq!(t.colors.palette.mask.count(), 0);
    assert_eq!(t.colors.palette.current[1], crate::color::DEFAULT[1]);
    assert_eq!(t.colors.palette.current[200], crate::color::DEFAULT[200]);
}

// Zig: "Terminal: OSC133A at x=0 ends a wide char wrap above it".
#[test]
fn osc133_a_at_x_0_ends_a_wide_char_wrap_above_it() {
    let mut t = term(12, 5);

    // The wide char wraps and leaves a spacer head in the last column.
    vt_write(&mut t, "0123456789a中\r\x1b]133;A\x07");
    t.screen().assert_integrity();

    assert!(!at(&t, Point::active(0, 0)).row.wrap());
    assert!(!at(&t, Point::active(0, 1)).row.wrap_continuation());
    assert_eq!(at(&t, Point::active(11, 0)).cell.wide(), Wide::Narrow);
}

// Zig: "Terminal: OSC133P at x=0 keeps a wrapped prompt's wrap".
#[test]
fn osc133_p_at_x_0_keeps_a_wrapped_prompts_wrap() {
    let mut t = term(12, 5);

    // The shell repaints the prompt's second row, starting with P at x=0.
    vt_write(
        &mut t,
        "\x1b]133;A;redraw=0\x070123456789abcdef\r\x1b]133;P;k=i\x07cdef",
    );

    t.resize(20, 5);

    assert_eq!(t.plain_string(), "0123456789abcdef");
}

/// How many styles the page under the cursor holds.
fn style_count(t: &Terminal) -> usize {
    // SAFETY: the cursor page is live.
    unsafe { (*t.screen().cursor_page()).styles().count() }
}

fn set_attributes(t: &mut Terminal, params: &[u16]) {
    t.set_attributes(crate::sgr::Parser {
        params,
        params_sep: Default::default(),
        idx: 0,
    });
}

// Zig: "Screen setAttributes applies several attributes with one style".
#[test]
fn set_attributes_applies_several_attributes_with_one_style() {
    let mut t = term(80, 24);
    set_attributes(&mut t, &[1, 3, 38, 5, 100]);
    let id = t.screen().cursor.style_id;
    let style = t.screen().cursor.style;
    assert_ne!(id, style::DEFAULT_ID);
    assert!(style.flags.bold && style.flags.italic);
    assert_eq!(style.fg_color, style::Color::Palette(100));
    assert_eq!(style_count(&t), 1);

    // A sequence that ends at the same style keeps the ID.
    set_attributes(&mut t, &[0, 1, 3, 38, 5, 100]);
    assert_eq!(t.screen().cursor.style_id, id);
    assert_eq!(style_count(&t), 1);

    // One that ends at the default style releases it.
    set_attributes(&mut t, &[1, 0]);
    assert_eq!(t.screen().cursor.style_id, style::DEFAULT_ID);
    assert_eq!(style_count(&t), 0);

    // An empty sequence is a reset.
    t.set_attribute(Attribute::Bold);
    set_attributes(&mut t, &[]);
    assert_eq!(t.screen().cursor.style_id, style::DEFAULT_ID);
    assert_eq!(style_count(&t), 0);
}
