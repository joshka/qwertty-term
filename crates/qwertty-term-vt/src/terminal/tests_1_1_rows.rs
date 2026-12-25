//! Ports of the `Terminal.zig` inline tests that libghostty-vt 1.1.0 added for
//! moving, erasing and resizing rows. Each test names its Zig original.

use super::tests_1_1::{at, term, vt_write};
use super::*;
use crate::color::Rgb;
use crate::csi::{EraseDisplay, EraseLine};
use crate::page::{Row, Wide};
use crate::point::Point;
use crate::sgr::Attribute;

const PLACEHOLDER: u32 = 0x10EEEE;

pub(super) fn active(x: CellCountInt, y: CellCountInt) -> Point {
    Point::active(x, y as u32)
}

pub(super) fn is_dirty(t: &Terminal, pt: Point) -> bool {
    t.screen().pages.is_dirty(pt)
}

pub(super) fn grapheme(t: &Terminal, pt: Point) -> Option<Vec<u32>> {
    let found = t.screen().pages.get_cell(pt).unwrap();
    // SAFETY: `get_cell` returns live pointers and nothing has run since.
    unsafe {
        let page = t.screen().pages.pin(pt).unwrap().page();
        (*page).lookup_grapheme(found.cell).map(|s| (*s).to_vec())
    }
}

/// The page node that holds an active row.
pub(super) fn node(t: &Terminal, y: CellCountInt) -> *mut crate::pagelist::Node {
    t.screen().pages.pin(active(0, y)).unwrap().node
}

fn mark_prompt(t: &mut Terminal, y: CellCountInt) {
    let found = t.screen().pages.get_cell(active(0, y)).unwrap();
    // SAFETY: `get_cell` returns live pointers and nothing has run since.
    unsafe { (*found.row).set_semantic_prompt(RowSemanticPrompt::Prompt) };
}

fn assert_default_metadata(t: &Terminal, y: CellCountInt) {
    let row = at(t, active(0, y)).row;
    assert!(!row.wrap(), "row {y}");
    assert!(!row.wrap_continuation(), "row {y}");
    assert_eq!(row.semantic_prompt(), RowSemanticPrompt::None, "row {y}");
}

/// Verify every page, whether or not the integrity feature is on.
pub(super) fn verify_pages(t: &Terminal) {
    let mut node = t.screen().pages.first_node();
    while !node.is_null() {
        // SAFETY: the node list is live.
        unsafe {
            (*t.screen().pages.node_page_ptr(node))
                .verify_integrity()
                .unwrap();
            node = (*node).next;
        }
    }
}

fn rows_with_history(t: &Terminal) -> usize {
    t.screen().pages.total_rows()
}

pub(super) fn term_sb(cols: CellCountInt, rows: CellCountInt, max_scrollback: usize) -> Terminal {
    Terminal::new(Options {
        cols,
        rows,
        max_scrollback_bytes: Some(max_scrollback),
        ..Options::default()
    })
    .unwrap()
}

/// Linefeed until the last `below` active rows are on a second page.
fn cross_page(t: &mut Terminal, below: CellCountInt) {
    let boundary = t.rows - below;
    while node(t, boundary) == node(t, boundary - 1) {
        t.linefeed();
    }
}

// Zig: "Terminal: grapheme transfer when widening wraps to the next line".
#[test]
fn grapheme_transfer_when_widening_wraps_to_the_next_line() {
    let mut t = term(3, 5);
    t.modes.set(Mode::GraphemeCluster, true);
    t.cursor_right(2);

    // The ZWJ attaches without changing the width, so the cell has grapheme
    // data by the time the second emoji widens it.
    for c in [0x263A, 0x200D, 0x2764] {
        t.print(c);
    }

    // The old cell becomes a spacer head on the wrapped row.
    let old = at(&t, Point::screen(2, 0));
    assert_eq!(old.cell.wide(), Wide::SpacerHead);
    assert!(old.row.wrap());

    // The grapheme moved with the base codepoint.
    let new = at(&t, Point::screen(0, 1)).cell;
    assert_eq!(new.codepoint(), 0x263A);
    assert_eq!(new.wide(), Wide::Wide);
    assert_eq!(
        grapheme(&t, Point::screen(0, 1)),
        Some(vec![0x200D, 0x2764])
    );
    assert_eq!(at(&t, Point::screen(1, 1)).cell.wide(), Wide::SpacerTail);
}

// Zig: "Terminal: grapheme transfer when widening wraps below the scroll region".
#[test]
fn grapheme_transfer_when_widening_wraps_below_the_scroll_region() {
    let mut t = term(3, 3);
    t.modes.set(Mode::GraphemeCluster, true);
    t.set_top_and_bottom_margin(1, 2);
    t.set_cursor_pos(3, 3);
    for c in [0x2764, 0x200D, 0x1F44D] {
        t.print(c);
    }

    assert_eq!(at(&t, active(0, 2)).cell.codepoint(), 0x2764);
    assert_eq!(grapheme(&t, active(0, 2)), Some(vec![0x200D, 0x1F44D]));
}

// Zig: "Terminal: grapheme transfer when widening scrolls a single row".
#[test]
fn grapheme_transfer_when_widening_scrolls_a_single_row() {
    for alternate in [false, true] {
        for margins in [false, true] {
            let mut t = term(5, 1);
            t.modes.set(Mode::GraphemeCluster, true);
            if alternate {
                t.switch_screen(ScreenKey::Alternate);
            }

            // Leave a grapheme on the row above, in scrollback. It must stay
            // there untouched when the cluster wraps below it.
            t.set_cursor_pos(1, 5);
            t.print('a' as u32);
            t.print(0x0301);
            t.index();

            if margins {
                t.modes.set(Mode::EnableLeftAndRightMargin, true);
                t.set_left_and_right_margin(3, 0);
            }
            t.set_cursor_pos(1, 5);
            for c in [0x2764, 0x200D, 0x1F44D] {
                t.print(c);
            }

            let base = active(if margins { 2 } else { 0 }, 0);
            assert_eq!(at(&t, base).cell.codepoint(), 0x2764);
            assert_eq!(grapheme(&t, base), Some(vec![0x200D, 0x1F44D]));

            // The alternate screen has no scrollback to check.
            if !alternate {
                let history = Point::screen(4, 0);
                assert_eq!(at(&t, history).cell.codepoint(), 'a' as u32);
                assert_eq!(grapheme(&t, history), Some(vec![0x0301]));
            }
        }
    }
}
// Zig: "Terminal: VS15 narrows wide cell under cursor with wraparound disabled".
#[test]
fn vs15_narrows_wide_cell_under_cursor_with_wraparound_disabled() {
    let mut t = term(5, 5);
    t.modes.set(Mode::GraphemeCluster, true);
    t.modes.set(Mode::Wraparound, false);

    // A wide cell spanning columns 4 and 5.
    t.set_cursor_pos(1, 4);
    t.print(0x2614);

    // Make column 4 the right margin and put the cursor on the wide base.
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 4);
    t.set_cursor_pos(1, 4);
    t.print(0xFE0E);

    assert_eq!(t.screen().cursor.x, 3);
    assert!(!t.screen().cursor.pending_wrap);
    let base = at(&t, Point::screen(3, 0)).cell;
    assert_eq!(base.wide(), Wide::Narrow);
    assert!(base.has_grapheme());
    assert_eq!(at(&t, Point::screen(4, 0)).cell.wide(), Wide::Narrow);
}

// Zig: "Terminal: VS15 narrows wide cell under restored pending cursor".
#[test]
fn vs15_narrows_wide_cell_under_restored_pending_cursor() {
    let mut t = term(5, 5);
    t.modes.set(Mode::GraphemeCluster, true);
    t.modes.set(Mode::EnableLeftAndRightMargin, true);
    t.set_left_and_right_margin(1, 4);

    // Save a pending-wrap cursor at column 4.
    t.set_cursor_pos(1, 4);
    t.print('X' as u32);
    assert!(t.screen().cursor.pending_wrap);
    t.save_cursor();

    // Widen the margin and replace that cell with a wide character.
    t.set_left_and_right_margin(1, 5);
    t.set_cursor_pos(1, 4);
    t.print(0x2614);

    // Restoring also restores the pending wrap, so the lookup selects the wide
    // base under the cursor rather than its spacer tail.
    t.restore_cursor();
    assert!(t.screen().cursor.pending_wrap);
    t.print(0xFE0E);

    assert_eq!(t.screen().cursor.x, 4);
    assert!(!t.screen().cursor.pending_wrap);
    let base = at(&t, Point::screen(3, 0)).cell;
    assert_eq!(base.wide(), Wide::Narrow);
    assert!(base.has_grapheme());
    assert_eq!(at(&t, Point::screen(4, 0)).cell.wide(), Wide::Narrow);
}

// Zig: "Terminal: scrollClear across pages keeps cursor hyperlink refs page-local".
#[test]
fn scroll_clear_across_pages_keeps_cursor_hyperlink_refs_page_local() {
    // Minimized from a fuzz input: REP spills onto a second page, a hyperlink
    // starts, the cursor moves back onto the first page, and ED 22 scrolls.
    let mut t = term(200, 50);
    vt_write(
        &mut t,
        "A\x1b[48111b\x1b]8;;http://a\x1b\\\x1b[11A\x1b[22JB",
    );
    verify_pages(&t);
    vt_write(&mut t, "\x1b]8;;\x1b\\");
    verify_pages(&t);
}

// No Zig original. The page the cursor moves to grows to fit its style, which
// must not leave a second reference to the hyperlink.
#[test]
fn cursor_hyperlink_has_one_reference_after_its_new_page_grows() {
    let mut t = term(200, 50);
    cross_page(&mut t, 2);
    t.set_cursor_pos(1, 1);

    // Fill the style table of the second page.
    let last = node(&t, t.rows - 1);
    // SAFETY: the node is live.
    let page = unsafe { t.screen().pages.node_page_ptr(last) };
    for n in 0..=u16::MAX {
        let style = Style {
            bg_color: style::Color::Rgb(Rgb::new((n >> 8) as u8, n as u8, 1)),
            ..Style::default()
        };
        // SAFETY: the page is live, and nothing else refers to it here.
        let added = unsafe {
            let mem = (*page).memory_mut();
            (*page).styles().add(mem, style)
        };
        if added.is_err() {
            break;
        }
    }

    vt_write(&mut t, "\x1b[1m\x1b]8;;http://a\x1b\\");
    t.set_cursor_pos(t.rows as usize, 1);
    assert_ne!(node(&t, t.rows - 1), last, "the page did not grow");
    t.screen_mut().end_hyperlink();
    // SAFETY: the node is live.
    let page = unsafe { t.screen().pages.node_page_ptr(node(&t, t.rows - 1)) };
    // SAFETY: the page is live.
    assert_eq!(unsafe { (*page).hyperlink_set_mut().count() }, 0);
}

/// Shift a row with ten unique hyperlinks across a page boundary, onto a page
/// that starts without room for them.
fn hyperlink_dense_shift(dense_y: CellCountInt, seq: &str, expected: &str, moved_y: CellCountInt) {
    let mut t = term_sb(10, 5, 1024);
    cross_page(&mut t, 2);
    vt_write(&mut t, "\x1b[1;1H0\x1b[2;1H1\x1b[3;1H2\x1b[4;1H3\x1b[5;1H4");
    vt_write(&mut t, &format!("\x1b[{};1H", dense_y + 1));
    for (i, c) in ('A'..='J').enumerate() {
        vt_write(
            &mut t,
            &format!("\x1b]8;;http://example.com/{i}\x1b\\{c}\x1b]8;;\x1b\\"),
        );
    }
    assert_ne!(node(&t, dense_y), node(&t, moved_y));

    vt_write(&mut t, "\x1b[1;1H");
    vt_write(&mut t, seq);
    assert_eq!(t.plain_string(), expected);

    // Every cell of the dense row still resolves to its own hyperlink.
    let pin = t.screen().pages.pin(active(0, moved_y)).unwrap();
    let mut ids = std::collections::HashSet::new();
    for x in 0..10 {
        let found = t.screen().pages.get_cell(active(x, moved_y)).unwrap();
        // SAFETY: live pointers, nothing has run since.
        unsafe {
            assert!((*found.cell).hyperlink());
            ids.insert((*pin.page()).lookup_hyperlink(found.cell).unwrap());
        }
    }
    assert_eq!(ids.len(), 10);
    verify_pages(&t);
}

// Zig: "Terminal: insertLines hyperlink-dense row crosses page boundary".
#[test]
fn insert_lines_hyperlink_dense_row_crosses_page_boundary() {
    hyperlink_dense_shift(2, "\x1b[L", "\n0\n1\nABCDEFGHIJ\n3", 3);
}

// Zig: "Terminal: deleteLines hyperlink-dense row crosses page boundary".
#[test]
fn delete_lines_hyperlink_dense_row_crosses_page_boundary() {
    hyperlink_dense_shift(3, "\x1b[M", "1\n2\nABCDEFGHIJ\n4", 2);
}

// Zig: "Terminal: eraseChars clearing wrapped wide char marks spacer head row dirty".
#[test]
fn erase_chars_clearing_wrapped_wide_char_marks_spacer_head_row_dirty() {
    let mut t = term(5, 3);
    t.print_string("ABCD字");
    let head = at(&t, Point::screen(4, 0));
    assert_eq!(head.cell.wide(), Wide::SpacerHead);
    assert!(head.row.wrap());

    t.set_cursor_pos(2, 1);
    t.screen_mut().pages.clear_dirty();
    t.erase_chars(1);

    // Erasing the wide character also clears the spacer head on the previous
    // row, so that row must be dirty too.
    assert!(is_dirty(&t, Point::screen(0, 0)));
    assert!(is_dirty(&t, Point::screen(0, 1)));
    assert!(!is_dirty(&t, Point::screen(0, 2)));
    assert_eq!(at(&t, Point::screen(4, 0)).cell.wide(), Wide::Narrow);
}

// Zig: "Terminal: eraseLine complete resets wrap".
#[test]
fn erase_line_complete_resets_wrap() {
    let mut t = term(5, 5);
    t.print_string("ABCDE123");
    assert!(at(&t, active(0, 0)).row.wrap());

    t.set_cursor_pos(1, 1);
    t.erase_line(EraseLine::Complete, false);
    assert!(!at(&t, active(0, 0)).row.wrap());

    t.print('X' as u32);
    t.resize(10, 5);
    assert_eq!(t.plain_string(), "X\n123");
}

// Zig: "Terminal: eraseLine complete clears kitty placeholder flag".
#[test]
fn erase_line_complete_clears_kitty_placeholder_flag() {
    let mut t = term(5, 5);
    t.print(PLACEHOLDER);
    assert!(at(&t, active(0, 0)).row.kitty_virtual_placeholder());
    t.erase_line(EraseLine::Complete, false);
    assert!(!at(&t, active(0, 0)).row.kitty_virtual_placeholder());
}

// Zig: "Terminal: resize less cols without reflow cutting wide char tail".
#[test]
fn resize_less_cols_without_reflow_cutting_wide_char_tail() {
    let mut t = term(3, 1);
    t.print('a' as u32);
    t.print('一' as u32);
    t.modes.set(Mode::Wraparound, false);
    t.resize(2, 1);
    assert!(at(&t, active(1, 0)).cell.is_empty());
}

// Zig: "Terminal: resize prompt redraw keeps the previous prompt when reflow joins rows".
#[test]
fn resize_prompt_redraw_keeps_the_previous_prompt_when_reflow_joins_rows() {
    let mut t = term(10, 8);
    vt_write(
        &mut t,
        "out\r\n\
         \x1b]133;A;cl=line\x07P1-abcdefghijk$ \x1b]133;B\x07\r\n\
         \x1b]133;D;0\x07\
         \x1b]133;A;cl=line\x07P2-abcdefghijk$ \x1b]133;B\x07ls",
    );

    // Widening joins each prompt into one row. Both rows must still be prompt
    // starts, or the redraw would clear the first prompt too.
    t.resize(30, 8);
    assert_eq!(t.plain_string(), "out\nP1-abcdefghijk$ ");
    for (y, mark) in [
        RowSemanticPrompt::None,
        RowSemanticPrompt::Prompt,
        RowSemanticPrompt::Prompt,
    ]
    .into_iter()
    .enumerate()
    {
        let row = at(&t, Point::screen(0, y as u32)).row;
        assert_eq!(row.semantic_prompt(), mark, "row {y}");
    }
}

// Zig: "Terminal: resize reflow doesn't join a prompt onto the row above".
#[test]
fn resize_reflow_doesnt_join_a_prompt_onto_the_row_above() {
    let mut t = term(12, 5);

    // Output wraps, then the shell returns to the start of the wrapped row and
    // clears it before printing its prompt there.
    vt_write(
        &mut t,
        "0123456789abcdef\r\x1b[K\x1b]133;A;redraw=0\x07$ \x1b]133;B\x07ls",
    );
    t.resize(20, 5);
    assert_eq!(t.plain_string(), "0123456789ab\n$ ls");
}

// Zig: "Terminal: resize prompt redraw doesn't pile up prompts when zsh redraws".
#[test]
fn resize_prompt_redraw_doesnt_pile_up_prompts_when_zsh_redraws() {
    let mut t = term(80, 10);
    for (i, cols) in [80, 60, 80, 60, 80, 100, 80, 40, 80]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            t.resize(cols, 10);
        }

        // What zsh writes after each resize: up by the rows the prompt took
        // above the cursor, erase below, then the prompt again.
        let start = if i == 0 {
            "out\r\n"
        } else {
            "\r\r\x1b[A\x1b[J"
        };
        let pad = " ".repeat(cols as usize - "LEFTRIGHT".len());
        vt_write(
            &mut t,
            &format!(
                "{start}\x1b]133;A;cl=line\x07LEFT{pad}RIGHT\r\n\
                 \x1b]133;P;k=s\x07> \x1b]133;B\x07ls"
            ),
        );

        // Exactly one prompt, right below the output.
        let str = t.plain_string();
        assert_eq!(str.matches("out").count(), 1, "{cols}: {str}");
        assert_eq!(str.matches("LEFT").count(), 1, "{cols}: {str}");
        assert_eq!(t.screen().cursor.y, 2, "{cols}: {str}");
    }
}

// Zig: "Terminal: resize prompt redraw clears prompts that reflow splits or joins".
#[test]
fn resize_prompt_redraw_clears_prompts_that_reflow_splits_or_joins() {
    // A two-line prompt as zsh's shell integration writes it. The first line is
    // exactly as wide as the screen.
    let two_line = "out\r\n\x1b]133;A;cl=line\x07LLLLLLLLLLLLLLLLLLLR\r\n\
                    \x1b]133;P;k=s\x07> \x1b]133;B\x07ls";
    let one_line = "out\r\n\x1b]133;A;cl=line\x07user@host ~/d $ \x1b]133;B\x07echo";
    // Bash redraws only the last line of its prompt.
    let bash = "out\r\n\x1b]133;A;redraw=last;cl=line\x07first\r\n\
                \x1b]133;P;k=s\x07abcdefghij";
    // The same, but the input wrapped.
    let bash_wrapped = "out\r\n\x1b]133;A;redraw=last;cl=line\x07first\r\n\
                        \x1b]133;P;k=s\x07abcdefghijklmno";
    // The prompt starts on a row that continues the output's row.
    let bash_after_cr = "0123456789abcdef\r\x1b[K\x1b]133;A;redraw=last;cl=line\x07$ ls";
    // The prompt is printed over an old line that had wrapped.
    let bash_over_output = "0123456789abcdef\x1b[H\x1b]133;A;redraw=last;cl=line\x07$ ls";
    // A command that filled its row, sent with the cursor back at its start.
    let bash_after_full_row = "\x1b]133;A;redraw=last;cl=line\x07$ \
                               \x1b]133;B\x07: xxxxxxxx \r\x1b[A\x1b[C\x1b[C\r\n\r\
                               \x1b]133;A;redraw=last;cl=line\x07$ ";

    // Only the text the shell won't redraw is left, and the cleared prompt
    // keeps the rows it had at the old width.
    for (input, cols, new_cols, text, x, y) in [
        (two_line, 20, 15, "out", 4, 2),
        (two_line, 20, 25, "out", 4, 2),
        (one_line, 30, 8, "out", 7, 1),
        (one_line, 30, 40, "out", 20, 1),
        (bash, 12, 6, "out\nfirst", 5, 2),
        (bash_wrapped, 12, 11, "out\nfirst", 3, 3),
        (bash_wrapped, 12, 20, "out\nfirst", 3, 3),
        (bash_wrapped, 12, 6, "out\nfirst", 3, 3),
        (bash_wrapped, 6, 20, "out\nfirst", 3, 4),
        (bash_after_cr, 12, 20, "0123456789ab", 4, 1),
        (bash_over_output, 12, 20, "\ncdef", 4, 0),
        (bash_after_full_row, 12, 20, "$ : xxxxxxxx", 2, 1),
    ] {
        let ctx = format!("{input:?} {cols} -> {new_cols}");
        let mut t = term(cols, 6);
        vt_write(&mut t, input);
        t.resize(new_cols, 6);

        let str = t.screen().dump_string(crate::point::Tag::Screen, true);
        assert_eq!(str, text, "{ctx}");
        assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (x, y), "{ctx}");
    }
}

// Zig: "Terminal: saved cursor survives repeated widening".
#[test]
fn saved_cursor_survives_repeated_widening() {
    let mut t = term(4, 5);
    t.print_string("abc\nAAA|");
    t.save_cursor();
    t.resize(5, 5);
    t.resize(6, 5);
    t.restore_cursor();
    t.print('X' as u32);
    assert_eq!(t.plain_string(), "abc\nAAA|X");
}

// Zig: "Terminal: resize pending wrap live and saved cursors".
#[test]
fn resize_pending_wrap_live_and_saved_cursors() {
    for (text, cols, pending_wrap, expected) in [
        // Widening leaves room after the formerly full line.
        ("ABCD", 6, false, "ABCDX"),
        // Narrowing can move the last character into the middle of a row.
        ("ABCD", 3, false, "ABC\nDX"),
        // Keep pending wrap when the last character still fills a row.
        ("ABCD", 2, true, "AB\nCD\nX"),
        // A height-only resize also preserves pending wrap.
        ("ABCD", 4, true, "ABCD\nX"),
        // Reflow can merge previously wrapped rows.
        ("ABCDEFGH", 6, false, "ABCDEF\nGHX"),
        // A wide character at the old right edge must not be overwritten.
        ("AB界", 6, false, "AB界X"),
        // A cursor without pending wrap must not advance an extra cell.
        ("ABC", 6, false, "ABCX"),
    ] {
        for restore in [false, true] {
            let ctx = format!("{text} -> {cols}, restore {restore}");
            let mut t = term(4, 5);
            t.print_string(text);
            if restore {
                t.save_cursor();
            }
            t.resize(cols, 6);
            if restore {
                t.restore_cursor();
            }
            assert_eq!(t.screen().cursor.pending_wrap, pending_wrap, "{ctx}");
            t.print('X' as u32);
            assert_eq!(t.plain_string(), expected, "{ctx}");
        }
    }
}

// Zig: "Terminal: scroll region linefeed recycled row has default metadata".
#[test]
fn scroll_region_linefeed_recycled_row_has_default_metadata() {
    let mut t = term(5, 5);

    // A soft-wrapped line across rows 0-2, so row 1 has both wrap flags set.
    t.print_string("AAAAAAAAAAAA");
    mark_prompt(&mut t, 1);

    // Row 1 is discarded and its storage becomes the new bottom row.
    t.set_top_and_bottom_margin(2, 4);
    t.set_cursor_pos(4, 1);
    t.linefeed();
    assert_default_metadata(&t, 3);
}

// Zig: "Terminal: alt screen scroll up recycled row has default metadata".
#[test]
fn alt_screen_scroll_up_recycled_row_has_default_metadata() {
    let mut t = term(5, 3);
    t.switch_screen_mode(SwitchScreenMode::M1049, true);
    t.print_string("AAAAAAA");
    mark_prompt(&mut t, 0);
    t.scroll_up(1);
    assert_default_metadata(&t, 2);
}

// Zig: "Terminal: insertLines count over region blanks row metadata".
#[test]
fn insert_lines_count_over_region_blanks_row_metadata() {
    let mut t = term(5, 5);
    t.print_string("AAAAAAAAAAAA");
    mark_prompt(&mut t, 1);
    t.set_cursor_pos(2, 1);
    t.insert_lines(10);
    for y in 1..5 {
        assert_default_metadata(&t, y);
    }
}

// Zig: "Terminal: deleteLines count over region blanks row metadata".
#[test]
fn delete_lines_count_over_region_blanks_row_metadata() {
    let mut t = term(5, 5);
    t.print_string("AAAAAAAAAAAA");
    mark_prompt(&mut t, 1);
    t.set_cursor_pos(2, 1);
    t.delete_lines(10);
    for y in 1..5 {
        assert_default_metadata(&t, y);
    }
}

// Zig: "Terminal: deleteLines blank row does not retain semantic prompt".
#[test]
fn delete_lines_blank_row_does_not_retain_semantic_prompt() {
    let mut t = term(5, 3);
    t.print('$' as u32);
    mark_prompt(&mut t, 0);
    t.set_cursor_pos(1, 1);
    t.delete_lines(1);
    assert_default_metadata(&t, 2);
}

// Zig: "Terminal: insertLines and deleteLines in margins keep semantic prompt".
#[test]
fn insert_lines_and_delete_lines_in_margins_keep_semantic_prompt() {
    // Margins 3;10 leave the prompt in place and 1;8 move it.
    for split in [false, true] {
        for (seq, margins, prompt_y, check_y) in [
            ("\x1b[L", "\x1b[3;10s", 3, 3),
            ("\x1b[L", "\x1b[1;8s", 2, 3),
            ("\x1b[M", "\x1b[3;10s", 2, 2),
            ("\x1b[M", "\x1b[1;8s", 3, 2),
        ] {
            let ctx = format!("{seq:?} {margins:?} split {split}");
            let mut t = term_sb(10, 5, 1024);
            if split {
                cross_page(&mut t, 2);
            }
            assert_eq!(node(&t, 2) != node(&t, 3), split);

            vt_write(
                &mut t,
                &format!(
                    "\x1b[{};1H\x1b]133;A\x07$ \x1b]133;C\x07\x1b[?69h{margins}\x1b[3;3H{seq}",
                    prompt_y + 1
                ),
            );

            let got = at(&t, active(0, check_y));
            assert_eq!(
                got.cell.semantic_content(),
                crate::page::SemanticContent::Prompt,
                "{ctx}"
            );
            assert_eq!(
                got.row.semantic_prompt(),
                RowSemanticPrompt::Prompt,
                "{ctx}"
            );
        }
    }
}

// Zig: "Terminal: insertLines in margins keeps kitty placeholder flag".
#[test]
fn insert_lines_in_margins_keeps_kitty_placeholder_flag() {
    let mut t = term_sb(10, 5, 1024);
    cross_page(&mut t, 2);

    // A styled placeholder at the start of row 3.
    vt_write(&mut t, "\x1b[4;1H\x1b[38;5;1m\u{10EEEE}\x1b[m");

    // IL across the page boundary with the placeholder outside the margins.
    vt_write(&mut t, "\x1b[?69h\x1b[3;10s\x1b[3;3H\x1b[L");
    let got = at(&t, active(0, 3));
    assert_eq!(got.cell.codepoint(), PLACEHOLDER);
    assert!(got.row.kitty_virtual_placeholder());

    // IL on one page moves the placeholder into row 4.
    vt_write(&mut t, "\x1b[1;4s\x1b[4;1H\x1b[L");
    let got = at(&t, active(0, 4));
    assert_eq!(got.cell.codepoint(), PLACEHOLDER);
    assert!(got.row.kitty_virtual_placeholder());
}

// Zig: "Terminal: eraseDisplay complete ignores stale prompt on recycled row".
#[test]
fn erase_display_complete_ignores_stale_prompt_on_recycled_row() {
    let mut t = term_sb(10, 3, 10_000);
    t.print_string("hello");

    // Discard a prompt row with a region scroll, which recycles its storage as
    // the blank bottom row. Without `seen` the prompt check is skipped.
    mark_prompt(&mut t, 1);
    t.screen_mut().semantic_prompt.seen = true;
    t.set_top_and_bottom_margin(2, 3);
    t.set_cursor_pos(3, 1);
    t.linefeed();
    t.set_top_and_bottom_margin(0, 0);

    t.erase_display(EraseDisplay::Complete, false);
    assert_eq!(rows_with_history(&t), t.rows as usize);
}

/// Ten lines of output at the top of a 15 row screen.
fn term_with_output() -> Terminal {
    let mut t = term_sb(10, 15, 10_000);
    for _ in 0..10 {
        vt_write(&mut t, "x\r\n");
    }
    t
}

// Zig: "Terminal: eraseDisplay complete at prompt not on last row scrolls".
#[test]
fn erase_display_complete_at_prompt_not_on_last_row_scrolls() {
    let mut t = term_with_output();
    vt_write(&mut t, "\x1b]133;A\x07$ \x1b]133;B\x07\x1b[H\x1b[2J");
    assert!(rows_with_history(&t) > t.rows as usize);
}

// Zig: "Terminal: eraseDisplay complete while a command runs does not scroll".
#[test]
fn erase_display_complete_while_a_command_runs_does_not_scroll() {
    let mut t = term_with_output();
    vt_write(
        &mut t,
        "\x1b]133;A\x07$ \x1b]133;B\x07clear\r\n\x1b]133;C\x07",
    );

    // What macOS `clear` sends: erase the scrollback, then the screen.
    vt_write(&mut t, "\x1b[3J\x1b[H\x1b[2J");
    assert_eq!(rows_with_history(&t), t.rows as usize);
    assert_eq!(t.plain_string(), "");
}

// Zig: "Terminal: eraseDisplay complete at input-only prompt scrolls".
#[test]
fn erase_display_complete_at_input_only_prompt_scrolls() {
    let mut t = term_with_output();
    vt_write(&mut t, "\x1b]133;B\x07echo hi\r\nmore\x1b[H\x1b[2J");
    assert!(rows_with_history(&t) > t.rows as usize);
}

// Zig: "Terminal: eraseDisplay complete at input prompt copied from alt screen scrolls".
#[test]
fn erase_display_complete_at_input_prompt_copied_from_alt_screen_scrolls() {
    let mut t = term_with_output();

    // Leaving mode 1047 copies the cursor, including its input content, back to
    // the primary screen.
    vt_write(&mut t, "\x1b[?1047h\x1b]133;B\x07\x1b[?1047l");
    assert_eq!(t.screens.active_key(), ScreenKey::Primary);
    vt_write(&mut t, "echo hi\r\nmore\x1b[H\x1b[2J");
    assert!(rows_with_history(&t) > t.rows as usize);
}

// Zig: "Terminal: resize grows rows while viewport is scrolled up".
#[test]
fn resize_grows_rows_while_viewport_is_scrolled_up() {
    let mut t = term_sb(2, 1, 10_000);
    t.print_string("abcd");
    t.print_string("e");
    t.scroll_viewport(ScrollViewport::Delta(-1));
    t.print_string("fgh");
    assert!(!t.screen().viewport_is_bottom());

    // Reflow to 4 columns leaves two rows, so growing to four pulls in every
    // row and the scrolled-up viewport becomes the active area.
    t.resize(4, 4);
    assert!(t.screen().viewport_is_bottom());
}

// Zig: "Terminal: resize grows rows while viewport is scrolled up, cursor not at bottom".
#[test]
fn resize_grows_rows_while_viewport_is_scrolled_up_cursor_not_at_bottom() {
    let mut t = term_sb(5, 3, 10_000);
    t.print_string("1\r\n2\r\n3\r\n4\r\n5\r\n6");
    t.set_cursor_pos(1, 1);
    t.scroll_viewport(ScrollViewport::Delta(-1));
    assert!(!t.screen().viewport_is_bottom());

    // No scrollback is pulled down, so the viewport stays scrolled up.
    t.resize(5, 6);
    assert!(!t.screen().viewport_is_bottom());
}

// Zig: "Terminal: insertLines preserves wrap of rows shifted together".
#[test]
fn insert_lines_preserves_wrap_of_rows_shifted_together() {
    let mut t = term(3, 4);
    t.print_string("ABCDE");
    t.set_top_and_bottom_margin(1, 3);
    t.set_cursor_pos(1, 1);
    t.insert_lines(1);
    assert_eq!(t.plain_string_unwrapped(), "\nABCDE");
}

// Zig: "Terminal: deleteLines preserves wrap of rows shifted together".
#[test]
fn delete_lines_preserves_wrap_of_rows_shifted_together() {
    let mut t = term(3, 4);
    vt_write(&mut t, "1\r\nABCDE");
    t.set_top_and_bottom_margin(1, 3);
    t.set_cursor_pos(1, 1);
    t.delete_lines(1);
    assert_eq!(t.plain_string_unwrapped(), "ABCDE");
}

// Zig: "Terminal: insertLines and deleteLines soft wrap state".
#[test]
fn insert_lines_and_delete_lines_soft_wrap_state() {
    // Rows 1, 3, 5 and 7 wrap, and rows 2, 4, 6 and 8 continue them.
    let fill = "\x1b[Haaaaaaaaaa\
                AAA\r\nbbbbbbbbbbBBB\r\nccccccccccCCC\r\nddddddddddDDD";

    // 'w' wraps into the next row, 'c' continues the previous row, 'b' is both
    // and '.' is neither.
    for (ops, expected) in [
        ("", "wcwcwcwc"),
        // Rows that move together keep their state.
        ("\x1b[3;1H\x1b[L", "wc.wcwc."),
        ("\x1b[3;1H\x1b[3L", "wc...wc."),
        ("\x1b[3;1H\x1b[99L", "wc......"),
        ("\x1b[3;1H\x1b[2M", "wcwcwc.."),
        ("\x1b[3;1H\x1b[99M", "wc......"),
        // Inserting between the two rows of a pair splits it.
        ("\x1b[2;1H\x1b[L", "...wcwc."),
        ("\x1b[3;6r\x1b[4;1H\x1b[L", "wc....wc"),
        // Deleting one row of a pair leaves the other on its own.
        ("\x1b[3;1H\x1b[M", "wc.wcwc."),
        ("\x1b[2;1H\x1b[M", ".wcwcwc."),
        ("\x1b[4;1H\x1b[2M", "wc..wc.."),
        ("\x1b[3;6r\x1b[4;1H\x1b[M", "wc.wc.wc"),
        // A region with a pair on each side of both edges.
        ("\x1b[3;6r\x1b[3;1H\x1b[L", "wc.wc.wc"),
        ("\x1b[3;6r\x1b[3;1H\x1b[M", "wc.wc.wc"),
        // A region whose top and bottom edges each split a pair.
        ("\x1b[2;5r\x1b[2;1H\x1b[L", "...wc.wc"),
        ("\x1b[2;5r\x1b[2;1H\x1b[M", ".wc...wc"),
        // SU, SD and RI go through the same code.
        ("\x1b[2;5r\x1b[S", ".wc...wc"),
        ("\x1b[2;5r\x1b[T", "...wc.wc"),
        ("\x1b[2;5r\x1b[2;1H\x1bM", "...wc.wc"),
        // Margins move cells, not rows, so every row keeps its state.
        ("\x1b[?69h\x1b[3;8s\x1b[3;3H\x1b[L", "wcwcwcwc"),
        ("\x1b[?69h\x1b[3;8s\x1b[3;3H\x1b[M", "wcwcwcwc"),
    ] {
        let mut t = term(10, 8);
        vt_write(&mut t, fill);
        vt_write(&mut t, ops);
        let actual: String = (0..8)
            .map(|y| {
                let row = at(&t, active(0, y)).row;
                match (row.wrap(), row.wrap_continuation()) {
                    (true, true) => 'b',
                    (true, false) => 'w',
                    (false, true) => 'c',
                    (false, false) => '.',
                }
            })
            .collect();
        assert_eq!(actual, expected, "{ops:?}");
    }
}

// Zig: "Terminal: insertLines and deleteLines clear a spacer head with its wrap".
#[test]
fn insert_lines_and_delete_lines_clear_a_spacer_head_with_its_wrap() {
    for op in ["\x1b[L", "\x1b[M"] {
        let mut t = term(5, 4);
        t.print_string("AAAA\u{1F600}B");
        let head = at(&t, active(4, 0));
        assert!(head.row.wrap());
        assert_eq!(head.cell.wide(), Wide::SpacerHead);

        t.set_cursor_pos(2, 1);
        vt_write(&mut t, op);
        let head = at(&t, active(4, 0));
        assert!(!head.row.wrap(), "{op:?}");
        assert_eq!(head.cell.wide(), Wide::Narrow, "{op:?}");
    }
}

// Zig: "Terminal: insertLines and deleteLines keep soft wraps across a page boundary".
#[test]
fn insert_lines_and_delete_lines_keep_soft_wraps_across_a_page_boundary() {
    fn wraps(t: &Terminal) -> Vec<(bool, bool)> {
        (0..7)
            .map(|y| {
                let row = at(t, active(0, y)).row;
                (row.wrap(), row.wrap_continuation())
            })
            .collect()
    }
    const N: (bool, bool) = (false, false);
    const W: (bool, bool) = (true, false);
    const C: (bool, bool) = (false, true);

    // Three wrapped pairs, with the second one straddling the page boundary.
    let mut t = term_sb(5, 7, 1024 * 1024);
    cross_page(&mut t, 3);
    vt_write(&mut t, "\x1b[2;1HaaaaaAA\r\nbbbbbBB\r\ncccccCC");
    assert_ne!(node(&t, 3), node(&t, 4));

    t.set_cursor_pos(2, 1);
    t.insert_lines(1);
    assert_eq!(t.plain_string_unwrapped(), "\n\naaaaaAA\nbbbbbBB\nccccc");
    assert_eq!(wraps(&t), [N, N, W, C, W, C, N]);

    t.delete_lines(1);
    assert_eq!(t.plain_string_unwrapped(), "\naaaaaAA\nbbbbbBB\nccccc");
    assert_eq!(wraps(&t), [N, W, C, W, C, N, N]);
}

// Zig: "Terminal: fullReset" leaves the mouse shape alone; it has no test there.
#[test]
fn full_reset_keeps_the_mouse_shape() {
    let mut t = term(5, 5);
    t.mouse_shape = MouseShape::Pointer;
    t.full_reset();
    assert_eq!(t.mouse_shape, MouseShape::Pointer);
}

// Not a Zig test: scrolling without scrollback reuses the discarded row, whose wrap state must not
// survive (Screen.zig:1040, Screen.zig:1394-1411).
#[test]
fn scrolling_without_scrollback_drops_the_wrap_of_the_discarded_row() {
    for (cols, rows, input) in [
        (2, 2, "abcde"),
        (1, 1, "ab"),
        (1, 2, "abc"),
        (2, 3, "abcdefgh"),
    ] {
        let mut t = Terminal::new(Options {
            cols,
            rows,
            max_scrollback_bytes: Some(0),
            ..Default::default()
        })
        .unwrap();
        vt_write(&mut t, input);
        let last = at(&t, active(0, rows - 1)).row;
        assert!(!last.wrap(), "{input:?} on {cols}x{rows}");
        assert!(last.wrap_continuation(), "{input:?} on {cols}x{rows}");
    }
}

// Not a Zig test: the terminal-wide image settings, which a screen created later copies, and which
// RIS keeps.
#[test]
fn kitty_graphics_settings_reach_every_screen() {
    use crate::kitty::image::Limits;
    let mut t = term(5, 5);
    let mut limits = Limits::all_with_temp_dir(std::path::Path::new("/somewhere"));
    t.set_kitty_graphics_loading_limits(limits.clone());
    vt_write(&mut t, "\x1b[?1049h");
    assert_eq!(t.screen().kitty_images.image_limits, limits);

    limits.file = false;
    limits.shared_memory = false;
    t.set_kitty_graphics_loading_limits(limits.clone());
    assert_eq!(t.screen().kitty_images.image_limits, limits);
    vt_write(&mut t, "\x1b[?1049l");
    assert_eq!(t.screen().kitty_images.image_limits, limits);
    vt_write(&mut t, "\x1bc");
    assert_eq!(t.screen().kitty_images.image_limits, limits);

    // Terminal.zig:4795 replaces every permission, including the temporary directory.
    t.set_kitty_graphics_loading_limits(Limits::DIRECT);
    assert_eq!(t.screen().kitty_images.image_limits, Limits::DIRECT);
    vt_write(&mut t, "\x1b[?1049h");
    assert_eq!(t.screen().kitty_images.image_limits, Limits::DIRECT);
}

// Not a Zig test: `scrollViewport` with `delta_prompt` moves between prompts.
#[test]
fn scroll_viewport_by_prompts() {
    let mut t = term(5, 2);
    vt_write(
        &mut t,
        "\x1b]133;A\x07a\r\n\x1b]133;C\x07\r\n\r\n\x1b]133;A\x07b\r\n\x1b]133;C\x07\r\n\r\n",
    );
    let first = |t: &Terminal| t.plain_string().lines().next().unwrap_or("").to_owned();
    t.scroll_viewport(ScrollViewport::DeltaPrompt(-1));
    assert_eq!(first(&t), "b");
    t.scroll_viewport(ScrollViewport::DeltaPrompt(-1));
    assert_eq!(first(&t), "a");
    t.scroll_viewport(ScrollViewport::DeltaPrompt(0));
    assert_eq!(first(&t), "a");
    t.scroll_viewport(ScrollViewport::DeltaPrompt(1));
    assert_eq!(first(&t), "b");
}

// Not a Zig test: which rows a later erase marks dirty depends on whether scrolling left them blank
// (Screen.zig:1143, Screen.zig:1409).
#[test]
fn rows_from_scrolling_are_blank_only_if_they_are_new() {
    let mut t = term(5, 3);
    vt_write(&mut t, "a\r\nb\r\nc\r\n");
    assert!(at(&t, active(0, 2)).row.blank());

    let mut t = Terminal::new(Options {
        cols: 5,
        rows: 4,
        max_scrollback_bytes: Some(0),
        ..Default::default()
    })
    .unwrap();
    vt_write(&mut t, "\x1b[2;3r\x1b[3;1H\n");
    assert!(!at(&t, active(0, 2)).row.blank());
}

// Not a Zig test: a resize keeps an extra reference to the cursor's style and link, and gives it
// back (Screen.zig:2193-2208, Screen.zig:2375).
#[test]
fn resize_returns_its_references_to_the_cursor_style_and_link() {
    for sizes in [[(9, 5), (5, 6)], [(10, 5), (1, 6)], [(5, 3), (5, 4)]] {
        let mut t = term(5, 3);
        vt_write(&mut t, "\x1b[?7l\x1b[1m\x1b]8;;http://a\x1b\\Q");
        for (cols, rows) in sizes {
            t.resize(cols, rows);
            verify_pages(&t);
        }
        vt_write(&mut t, "\x1b[0m\x1b]8;;\x1b\\\x1b[H\x1b[2J\x1b[3J");
        // SAFETY: the cursor's page is live.
        let used = unsafe {
            let page = &*t.screen().cursor_page();
            (page.usage().styles.used, page.hyperlink_count())
        };
        assert_eq!(used, (0, 0), "{sizes:?}");
    }
}

pub(super) fn clear_dirty(t: &mut Terminal) {
    t.screen_mut().pages.clear_dirty();
}

/// Change the row at an active y.
fn with_row(t: &mut Terminal, y: CellCountInt, f: impl FnOnce(&mut Row)) {
    let found = t.screen().pages.get_cell(active(0, y)).unwrap();
    // SAFETY: `get_cell` returns live pointers and nothing has run since.
    unsafe { f(&mut *found.row) }
}

/// Which active rows are blank.
fn blanks(t: &Terminal) -> Vec<bool> {
    (0..t.rows)
        .map(|y| at(t, active(0, y)).row.blank())
        .collect()
}

// Zig: "Terminal: blank bit with colored blank cells".
#[test]
fn blank_bit_with_colored_blank_cells() {
    let mut t = term(5, 3);
    t.erase_display(EraseDisplay::Complete, false);
    assert!(blanks(&t)[0]);

    // Erasing with a background color writes colored cells, for part of a row or
    // all of it.
    t.set_attribute(Attribute::DirectColorBg(Rgb::new(0xFF, 0, 0)));
    t.set_cursor_pos(1, 2);
    t.erase_chars(2);
    assert!(!blanks(&t)[0]);
    t.set_cursor_pos(2, 1);
    t.erase_line(EraseLine::Complete, false);
    assert!(!blanks(&t)[1]);

    // Erasing it again with no background color makes it blank.
    t.set_attribute(Attribute::Unset);
    t.erase_line(EraseLine::Complete, false);
    assert!(blanks(&t)[1]);
    verify_pages(&t);
}

// Zig: "Terminal: eraseDisplay below skips blank rows".
#[test]
fn erase_display_below_skips_blank_rows() {
    let mut t = term(5, 3);
    t.erase_display(EraseDisplay::Complete, false);
    t.set_cursor_pos(1, 1);
    t.print_string("ABC");
    with_row(&mut t, 1, |row| row.set_wrap(true));
    clear_dirty(&mut t);

    t.set_cursor_pos(1, 1);
    t.erase_display(EraseDisplay::Below, false);

    // The row with text is cleared, dirty and now blank.
    assert!(is_dirty(&t, active(0, 0)));
    assert!(blanks(&t)[0]);
    // The blank row only has its metadata reset.
    assert!(!is_dirty(&t, active(0, 1)));
    assert!(!at(&t, active(0, 1)).row.wrap());
    assert!(blanks(&t)[1]);
}

// Zig: "Terminal: protected eraseDisplay leaves blank rows alone".
#[test]
fn protected_erase_display_leaves_blank_rows_alone() {
    let mut t = term(5, 3);
    t.erase_display(EraseDisplay::Complete, false);
    with_row(&mut t, 1, |row| row.set_wrap(true));
    clear_dirty(&mut t);

    t.erase_display(EraseDisplay::Complete, true);
    assert!(!is_dirty(&t, active(0, 1)));
    assert!(at(&t, active(0, 1)).row.wrap());
    assert!(blanks(&t)[1]);
}

// Zig: "Terminal: blank bit moves with rows".
#[test]
fn blank_bit_moves_with_rows() {
    let mut t = term(5, 5);
    t.erase_display(EraseDisplay::Complete, false);
    t.set_cursor_pos(3, 1);
    t.print_string("A");

    // Scrolling a region moves the text up a row.
    t.set_top_and_bottom_margin(2, 4);
    t.set_cursor_pos(4, 1);
    t.index();
    assert!(!blanks(&t)[1]);
    assert!(blanks(&t)[0]);

    // Inserting and deleting lines move it down and back up.
    t.set_top_and_bottom_margin(0, 0);
    t.set_cursor_pos(1, 1);
    t.insert_lines(1);
    assert!(!blanks(&t)[2]);
    t.delete_lines(1);
    assert_eq!(blanks(&t)[..3], [true, false, true]);
    verify_pages(&t);
}

// Zig: "Terminal: eraseLine on a blank row keeps it blank".
#[test]
fn erase_line_on_a_blank_row_keeps_it_blank() {
    for (mode, resets_wrap) in [
        (EraseLine::Right, true),
        (EraseLine::Left, false),
        (EraseLine::Complete, true),
    ] {
        let mut t = term(5, 3);
        t.erase_display(EraseDisplay::Complete, false);
        with_row(&mut t, 1, |row| row.set_wrap(true));
        t.set_cursor_pos(2, 3);
        t.screen_mut().cursor.pending_wrap = true;
        clear_dirty(&mut t);

        t.erase_line(mode, false);
        assert!(blanks(&t)[1]);
        assert!(!t.screen().cursor.pending_wrap);
        assert_eq!(at(&t, active(0, 1)).row.wrap(), !resets_wrap);
        let dirty = [0, 1, 2].map(|y| is_dirty(&t, active(0, y)));
        assert_eq!(dirty, [false, true, false]);
        verify_pages(&t);
    }
}

// Zig: "Terminal: eraseChars on a blank row keeps it blank".
#[test]
fn erase_chars_on_a_blank_row_keeps_it_blank() {
    let mut t = term(5, 3);
    t.erase_display(EraseDisplay::Complete, false);
    with_row(&mut t, 1, |row| row.set_wrap(true));
    t.set_cursor_pos(2, 2);
    clear_dirty(&mut t);

    t.erase_chars(2);
    assert!(blanks(&t)[1]);
    assert!(is_dirty(&t, active(0, 1)));
    assert!(!at(&t, active(0, 1)).row.wrap());
    verify_pages(&t);
}

// Zig: "Terminal: protected erases on a blank row keep it blank".
#[test]
fn protected_erases_on_a_blank_row_keep_it_blank() {
    let mut t = term(5, 3);
    // Once ISO protection has been used, every erase respects it.
    t.erase_display(EraseDisplay::Complete, false);
    t.set_protected_mode(ProtectedMode::Iso);
    t.set_protected_mode(ProtectedMode::Off);
    t.set_cursor_pos(2, 3);

    t.erase_line(EraseLine::Complete, false);
    t.erase_line(EraseLine::Right, true);
    t.erase_chars(3);
    assert!(blanks(&t)[1]);
    verify_pages(&t);
}

// Zig: "Terminal: Fitzpatrick skin tone widens a narrow base like VS16".
#[test]
fn fitzpatrick_skin_tone_widens_a_narrow_base_like_vs16() {
    // Emoji_Modifier_Base minus Emoji_Presentation in emoji-data.txt.
    let bases = [
        0x261D, 0x26F9, 0x270C, 0x270D, 0x1F3CB, 0x1F3CC, 0x1F574, 0x1F575, 0x1F590,
    ];
    // (x, wraparound, base x, base y, wide, cursor x, cursor y, pending wrap)
    // on a 3 column screen.
    let cases = [
        (0, true, 0, 0, true, 2, 0, false),
        (0, false, 0, 0, true, 2, 0, false),
        (1, true, 1, 0, true, 2, 0, true),
        (1, false, 1, 0, true, 2, 0, true),
        (2, true, 0, 1, true, 2, 1, false),
        (2, false, 2, 0, false, 2, 0, true),
    ];

    for second in [0xFE0F, 0x1F3FB, 0x1F3FC, 0x1F3FD, 0x1F3FE, 0x1F3FF] {
        for (x, wraparound, base_x, base_y, wide, cursor_x, cursor_y, pending) in cases {
            for base in bases {
                let ctx = format!("{base:x} {second:x} at {x}, wraparound {wraparound}");
                let mut t = term(3, 5);
                t.modes.set(Mode::GraphemeCluster, true);
                t.modes.set(Mode::Wraparound, wraparound);
                t.set_cursor_pos(1, x + 1);
                t.print(base);
                t.print(second);

                let cursor = &t.screen().cursor;
                assert_eq!((cursor.x, cursor.y), (cursor_x, cursor_y), "{ctx}");
                assert_eq!(cursor.pending_wrap, pending, "{ctx}");

                let pt = Point::screen(base_x, base_y);
                let cell = at(&t, pt).cell;
                assert_eq!(cell.codepoint(), base, "{ctx}");
                if wide {
                    assert_eq!(cell.wide(), Wide::Wide, "{ctx}");
                    assert_eq!(grapheme(&t, pt), Some(vec![second]), "{ctx}");
                    let tail = at(&t, Point::screen(base_x + 1, base_y)).cell;
                    assert_eq!(tail.wide(), Wide::SpacerTail, "{ctx}");
                    if base_y == 1 {
                        let head = at(&t, Point::screen(2, 0)).cell;
                        assert_eq!(head.wide(), Wide::SpacerHead, "{ctx}");
                    }
                } else {
                    assert_eq!(cell.wide(), Wide::Narrow, "{ctx}");
                    assert!(!cell.has_grapheme(), "{ctx}");
                }
            }
        }
    }
}
