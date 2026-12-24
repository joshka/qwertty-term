//! Inline tests from Screen.zig 1.1.0.

use super::tests::{init, resize, sel_active_pt, sel_pin, set_cursor_bold};
use super::*;
use crate::color::Rgb;
use crate::page::{Capacity, ContentTag};
use crate::pagelist::{Node, Viewport};
use crate::sgr::Attribute;

const URI: &[u8] = b"https://example.com/";
const LINK: &[u8] = b"http://example.com";
const THREE: &str = "1ABCD\n2EFGH\n3IJKL";
const FIVE: &str = "1ABCD\n2EFGH\n3IJKL\n4MNOP\n5QRST";
const SHORT: &str = "1A\n2B\n3C\n4D\n5E";

fn pin(s: &Screen) -> Pin {
    // SAFETY: Screen tracks this pin for the lifetime of the cursor.
    unsafe { *s.cursor.page_pin }
}

fn page(s: &Screen) -> &Page {
    s.pages.node_page(pin(s).node)
}

fn serial(s: &Screen, n: *mut Node) -> u64 {
    assert!(n == s.pages.first_node() || n == s.pages.last_node() || n == pin(s).node);
    // SAFETY: the node is in the live page list.
    unsafe { (*n).serial() }
}

/// Screen exposes the style commit step separately from the SGR transform.
fn attr(s: &mut Screen, a: Attribute<'_>) {
    s.cursor.style = s.cursor.style.with_attribute(a);
    s.manual_style_update().unwrap();
}

fn check_bold(s: &Screen) {
    assert_ne!(s.cursor.style_id, 0);
    // SAFETY: the cursor holds a reference to this style in its own page.
    assert!(unsafe { (*page(s).style_by_id(s.cursor.style_id)).flags.bold });
}

fn refs(
    s: &mut Screen,
    p: Pin,
    style: style::Id,
    link: crate::page::hyperlink::Id,
) -> (usize, usize) {
    assert!(p.node == pin(s).node || p.node == s.pages.first_node());
    // SAFETY: callers pass a pin to a retained page and IDs allocated on that page.
    unsafe {
        let page = &mut *s.pages.node_page_ptr(p.node);
        let mem = page.mem();
        (
            if style == 0 {
                0
            } else {
                page.styles().ref_count(mem, style) as usize
            },
            if link == 0 {
                0
            } else {
                page.hyperlink_set_mut().ref_count(mem, link) as usize
            },
        )
    }
}

fn cursor_refs(s: &mut Screen) -> (usize, usize) {
    refs(s, pin(s), s.cursor.style_id, s.cursor.hyperlink_id)
}

/// Advance to a fixed distance from the end of the first page.
fn fill_to(s: &mut Screen, remaining: u16) {
    let rows = page(s).capacity.rows;
    for _ in 0..rows - remaining {
        s.test_write_string("\n");
    }
}

fn verify(s: &Screen) {
    let mut n = s.pages.first_node();
    while !n.is_null() {
        s.pages.node_page(n).verify_integrity().unwrap();
        n = s.pages.node_next(n);
    }
}

// Zig: "Screen reset cursor pin is not garbage".
#[test]
fn reset_cursor_pin_is_not_garbage() {
    let mut s = init(80, 24, 1000);
    s.test_write_string("hello, world");
    s.reset();
    assert!(!pin(&s).garbage);
}

// Zig: "Screen resize erasing the cursor row leaves its pin not garbage".
#[test]
fn resize_erasing_the_cursor_row_leaves_its_pin_not_garbage() {
    let mut s = init(12, 6, 0);
    s.cursor_absolute(0, 5);
    s.test_write_string("x");
    s.cursor_absolute(0, 0);
    resize(&mut s, 12, 3, true);
    assert!(!pin(&s).garbage);
}

// Zig: "Screen write regrows compacted page capacity".
#[test]
fn write_regrows_compacted_page_capacity() {
    let mut s = init(80, 24, 0);
    let n = s.pages.compact(pin(&s).node).unwrap();
    let c = s.pages.node_page(n).capacity;
    assert_eq!(
        (
            c.styles,
            c.grapheme_bytes,
            c.string_bytes,
            c.hyperlink_bytes
        ),
        (0, 0, 0, 0)
    );
    s.cursor_reload();
    set_cursor_bold(&mut s);
    s.test_write_string("Aa");
    // SAFETY: the preceding cell is the 'a' just written on this row.
    let left = unsafe { s.cursor_cell_left(1) };
    s.append_grapheme(left, 0x301).unwrap();
    s.start_hyperlink(URI, None).unwrap();
    s.test_write_string("B");
    s.end_hyperlink();
    let p = page(&s);
    assert!(p.usage().styles.used >= 1);
    assert!(p.usage().hyperlink_set.used >= 1);
    assert!(p.grapheme_count() >= 1);
}

// Zig: "Screen scrollClear across pages migrates cursor style and hyperlink".
#[test]
fn scroll_clear_across_pages_migrates_cursor_style_and_hyperlink() {
    let mut s = init(10, 10, usize::MAX);
    fill_to(&mut s, 5);
    s.test_write_string("1\n2\n3\n4\n5\n6\n7\n8\n9\n10");
    assert_ne!(s.pages.first_node(), s.pages.last_node());
    s.cursor_absolute(0, 0);
    assert_eq!(pin(&s).node, s.pages.first_node());
    set_cursor_bold(&mut s);
    s.start_hyperlink(URI, None).unwrap();
    let old = pin(&s);
    let style = s.cursor.style_id;
    let link = s.cursor.hyperlink_id;
    assert_ne!(style, 0);
    assert_ne!(link, 0);
    s.scroll_clear();
    assert_ne!(pin(&s).node, old.node);
    assert_ne!(s.cursor.style_id, 0);
    assert_ne!(s.cursor.hyperlink_id, 0);
    let (a, b) = cursor_refs(&mut s);
    assert!(a > 0 && b > 0);
    assert_eq!(refs(&mut s, old, style, link), (0, 0));
    s.test_write_string("B");
}

fn bold_screen() -> Screen {
    let mut s = init(80, 24, 1000);
    assert_eq!(page(&s).usage().styles.used, 0);
    set_cursor_bold(&mut s);
    assert_ne!(s.cursor.style_id, 0);
    assert_eq!(page(&s).usage().styles.used, 1);
    s
}

// Zig: "Screen style basics".
#[test]
fn style_basics() {
    let mut s = bold_screen();
    assert!(s.cursor.style.flags.bold);
    attr(&mut s, Attribute::Italic);
    assert_ne!(s.cursor.style_id, 0);
    assert_eq!(page(&s).usage().styles.used, 1);
    assert!(s.cursor.style.flags.italic);
}

fn reset_style(a: Attribute<'_>) {
    let mut s = bold_screen();
    attr(&mut s, a);
    assert_eq!(s.cursor.style_id, 0);
    assert_eq!(page(&s).usage().styles.used, 0);
}

// Zig: "Screen style reset to default".
#[test]
fn style_reset_to_default() {
    reset_style(Attribute::ResetBold);
}

// Zig: "Screen style reset with unset".
#[test]
fn style_reset_with_unset() {
    reset_style(Attribute::Unset);
}

// Zig: "Screen clearRows active styled line".
#[test]
fn clear_rows_active_styled_line() {
    let mut s = bold_screen();
    s.test_write_string("hello world");
    attr(&mut s, Attribute::Unset);
    assert_eq!(page(&s).usage().styles.used, 1);
    s.clear_rows(Point::active(0, 0), None, false);
    assert_eq!(page(&s).usage().styles.used, 0);
    assert_eq!(s.dump_string(Tag::Screen, false), "");
}

// Zig: "Screen clearCells empty range".
#[test]
fn clear_cells_empty_range() {
    let s = Screen::init(Options::default());
    // SAFETY: the cached row belongs to the cursor page and 0..0 is in bounds.
    unsafe {
        s.clear_cells_page(s.cursor_page(), s.cursor.page_row, 0, 0);
    }
}

// Zig: "Screen clearRows uses stored page width".
#[test]
fn clear_rows_uses_stored_page_width() {
    let mut s = init(2, 1, 0);
    s.test_write_string("AB");
    let n = s.pages.first_node();
    s.pages.cols = 4;
    s.clear_rows(Point::screen(0, 0), None, false);
    let p = s.pages.node_page(n);
    // SAFETY: row zero belongs to this unchanged one-row page.
    let cells = unsafe { &*p.get_cells(p.get_row(0)) };
    assert_eq!(cells.len(), 2);
    assert!(cells.iter().all(|c| c.is_empty()));
}

fn crossed() -> Screen {
    let mut s = init(10, 3, 1);
    let start = pin(&s).node;
    for _ in 0..page(&s).capacity.rows {
        s.cursor_down_or_scroll();
    }
    assert_ne!(start, pin(&s).node);
    s
}

// Zig: "Screen: cursorDown across pages preserves style".
#[test]
fn cursor_down_across_pages_preserves_style() {
    let mut s = crossed();
    s.cursor_up(1);
    assert_eq!(pin(&s).node, s.pages.first_node());
    set_cursor_bold(&mut s);
    check_bold(&s);
    s.cursor_down(1);
    check_bold(&s);
}

// Zig: "Screen: cursorUp across pages preserves style".
#[test]
fn cursor_up_across_pages_preserves_style() {
    let mut s = crossed();
    set_cursor_bold(&mut s);
    check_bold(&s);
    s.cursor_up(1);
    assert_eq!(pin(&s).node, s.pages.first_node());
    check_bold(&s);
}

// Zig: "Screen: cursorAbsolute across pages preserves style".
#[test]
fn cursor_absolute_across_pages_preserves_style() {
    let mut s = crossed();
    set_cursor_bold(&mut s);
    check_bold(&s);
    s.cursor_absolute(1, 1);
    assert_eq!(pin(&s).node, s.pages.first_node());
    check_bold(&s);
}

fn fill_styles(s: &mut Screen, n: *mut Node) {
    assert!(n == s.pages.first_node() || n == pin(s).node);
    // SAFETY: the live page is exclusively borrowed. Synthetic style references
    // are deliberately unowned until the full page is replaced.
    unsafe {
        let p = &mut *s.pages.node_page_ptr(n);
        p.pause_integrity_checks(true);
        let mem = p.mem();
        for i in 1u32.. {
            let [r, g, b, _] = i.to_le_bytes();
            let style =
                Style::default().with_attribute(Attribute::DirectColorBg(Rgb::new(r, g, b)));
            if p.styles().add(mem, style).is_err() {
                break;
            }
        }
    }
}

// Zig: "Screen: cursorAbsolute to page with insufficient capacity".
#[test]
fn cursor_absolute_to_page_with_insufficient_capacity() {
    let mut s = crossed();
    let first = s.pages.first_node();
    let last = pin(&s).node;
    fill_styles(&mut s, first);
    set_cursor_bold(&mut s);
    check_bold(&s);
    s.cursor_absolute(1, 1);
    assert_ne!(pin(&s).node, first);
    assert_ne!(pin(&s).node, last);
    check_bold(&s);
    verify(&s);
}

// Zig: "Screen: scrolling across pages preserves style".
#[test]
fn scrolling_across_pages_preserves_style() {
    let mut s = init(10, 3, 1);
    set_cursor_bold(&mut s);
    s.test_write_string(THREE);
    let start = pin(&s).node;
    for _ in 0..page(&s).capacity.rows - page(&s).size.rows + 1 {
        s.cursor_down_or_scroll();
    }
    assert_ne!(start, s.pages.last_node());
    check_bold(&s);
}

fn five() -> Screen {
    let mut s = init(5, 5, 0);
    s.test_write_string(FIVE);
    s
}

const SHIFTED: &str = "2EFGH\n3IJKL\n\n4MNOP\n5QRST";

// Zig: "Screen: cursorScrollRegionUp simple".
#[test]
fn cursor_scroll_region_up_simple() {
    let mut s = five();
    s.cursor_absolute(1, 2);
    s.cursor_scroll_region_up(2);
    assert_eq!((s.cursor.x, s.cursor.y), (1, 2));
    assert_eq!(s.dump_string(Tag::Screen, false), SHIFTED);
}

// Zig: "Screen: cursorScrollRegionUp renews page generation".
#[test]
fn cursor_scroll_region_up_renews_page_generation() {
    let mut s = five();
    s.cursor_absolute(0, 2);
    let n = pin(&s).node;
    let id = serial(&s, n);
    s.cursor_scroll_region_up(2);
    assert!(!s.pages.node_is_valid(n, id));
}

// Zig: "Screen: cursorScrollRegionUp moves selection".
#[test]
fn cursor_scroll_region_up_moves_selection() {
    let mut s = five();
    s.select(Some(Selection::init(
        sel_pin(&s, Point::active(0, 1)),
        sel_pin(&s, Point::active(4, 1)),
        false,
    )));
    s.cursor_absolute(0, 2);
    s.cursor_scroll_region_up(2);
    let sel = s.selection.as_ref().unwrap();
    assert_eq!(sel_active_pt(&s, sel.start()), (0, 0));
    assert_eq!(sel_active_pt(&s, sel.end()), (4, 0));
    assert_eq!(s.dump_string(Tag::Viewport, false), SHIFTED);
}

fn spanning() -> Screen {
    let mut s = init(10, 5, 10);
    fill_to(&mut s, 3);
    s.test_write_string(SHORT);
    s
}

fn scroll_region(a: Attribute<'_>) -> Screen {
    let mut s = spanning();
    s.cursor_absolute(0, 3);
    attr(&mut s, a);
    assert_eq!(pin(&s).node, s.pages.last_node());
    assert_eq!(pin(&s).y(), 0);
    s.cursor_scroll_region_up(2);
    assert_eq!(s.dump_string(Tag::Viewport, false), "1A\n3C\n4D\n\n5E");
    s
}

fn check_bg(s: &Screen, x: u16, y: u32, r: u8) {
    let c = s.pages.get_cell(Point::active(x, y)).unwrap();
    // SAFETY: the lookup returned a live cell, with no intervening mutation.
    let cell = unsafe { *c.cell };
    assert_eq!(cell.content_tag(), ContentTag::BgColorRgb);
    assert_eq!(cell.color_rgb(), (r, 0, 0));
}

// Zig: "Screen: cursorScrollRegionUp region spans pages".
#[test]
fn cursor_scroll_region_up_region_spans_pages() {
    let mut s = scroll_region(Attribute::Bold);
    assert_eq!((s.cursor.x, s.cursor.y), (0, 3));
    s.test_write_string("X");
    assert_eq!(page(&s).usage().styles.used, 1);
}

// Zig: "Screen: cursorScrollRegionUp region spans pages with background SGR".
#[test]
fn cursor_scroll_region_up_region_spans_pages_with_background_sgr() {
    let s = scroll_region(Attribute::DirectColorBg(Rgb::new(255, 0, 0)));
    for x in 0..s.cols() {
        check_bg(&s, x, 3, 255);
    }
}

// Zig: "Screen: cursorScrollRegionUp with styled erased row".
#[test]
fn cursor_scroll_region_up_with_styled_erased_row() {
    let mut s = init(5, 3, 0);
    set_cursor_bold(&mut s);
    s.test_write_string("1ABCD");
    attr(&mut s, Attribute::Unset);
    s.test_write_string("\n2EFGH\n3IJKL");
    s.cursor_absolute(0, 2);
    s.cursor_scroll_region_up(2);
    assert_eq!(s.dump_string(Tag::Screen, false), "2EFGH\n3IJKL");
    assert_eq!(page(&s).usage().styles.used, 0);
}

fn scroll_above(
    rows: u16,
    history: usize,
    remaining: Option<u16>,
    text: &str,
    expected: &str,
    dirty_rows: u32,
    check_generation: bool,
) -> Screen {
    let mut s = init(10, rows, history);
    if let Some(n) = remaining {
        fill_to(&mut s, n);
    }
    attr(&mut s, Attribute::DirectColorBg(Rgb::new(155, 0, 0)));
    s.test_write_string(text);
    s.cursor_absolute(0, 1);
    s.pages.clear_dirty();
    let first = s.pages.first_node();
    let last = s.pages.last_node();
    assert_eq!(pin(&s).node, first);
    if rows == 5 {
        assert_ne!(first, last);
    }
    let a = serial(&s, first);
    let b = serial(&s, last);
    s.cursor_scroll_above();
    if check_generation {
        assert!(!s.pages.node_is_valid(first, a));
        assert!(!s.pages.node_is_valid(last, b));
    }
    assert_eq!(s.dump_string(Tag::Viewport, false), expected);
    check_bg(&s, 0, 1, 155);
    for y in 0..dirty_rows {
        assert!(s.pages.is_dirty(Point::active(0, y)));
    }
    s
}

// Zig: "Screen: scroll above same page".
#[test]
fn scroll_above_same_page() {
    scroll_above(3, 10, None, THREE, "2EFGH\n\n3IJKL", 3, true);
}

// Zig: "Screen: scroll above same page but cursor on previous page".
#[test]
fn scroll_above_same_page_but_cursor_on_previous_page() {
    scroll_above(5, 10, Some(3), SHORT, "2B\n\n3C\n4D\n5E", 5, true);
}

// Zig: "Screen: scroll above same page but cursor on previous page last row".
#[test]
fn scroll_above_same_page_but_cursor_on_previous_page_last_row() {
    let mut s = scroll_above(5, 10, Some(2), SHORT, "2B\n\n3C\n4D\n5E", 5, false);
    attr(&mut s, Attribute::ResetBg);
    verify(&s);
}

// Zig: "Screen: scroll above creates new page".
#[test]
fn scroll_above_creates_new_page() {
    scroll_above(3, 10, Some(3), THREE, "2EFGH\n\n3IJKL", 3, true);
}

// Zig: "Screen: scroll above with cursor on non-final row".
#[test]
fn scroll_above_with_cursor_on_non_final_row() {
    scroll_above(
        4,
        10,
        Some(3),
        "1AB\n2BC\n3DE\n4FG",
        "2BC\n\n3DE\n4FG",
        3,
        false,
    );
}

// Zig: "Screen: scroll above no scrollback bottom of page".
#[test]
fn scroll_above_no_scrollback_bottom_of_page() {
    scroll_above(3, 0, Some(3), THREE, "2EFGH\n\n3IJKL", 3, false);
}

fn dense_row() -> Screen {
    let mut s = init(10, 5, 10000);
    fill_to(&mut s, 1);
    assert_eq!(s.pages.first_node(), s.pages.last_node());
    assert_eq!(page(&s).capacity.rows, page(&s).size.rows);
    assert_eq!(s.cursor.y, s.rows() - 1);
    for i in 0..s.cols() {
        s.start_hyperlink(format!("http://example.com/{i}").as_bytes(), None)
            .unwrap();
        s.test_write_string("A");
        s.end_hyperlink();
    }
    assert_eq!(page(&s).usage().hyperlink_set.used, s.cols() as usize);
    s
}

fn check_links(s: &Screen) {
    verify(s);
    let mut n = s.pages.first_node();
    while !n.is_null() {
        let p = s.pages.node_page(n);
        for y in 0..p.size.rows as usize {
            // SAFETY: the row and cells belong to this live page and are read only.
            unsafe {
                let row = p.get_row(y);
                if (*row).hyperlink() {
                    for c in &*p.get_cells(row) {
                        if c.hyperlink() {
                            assert!(p.lookup_hyperlink(c).is_some());
                        }
                    }
                }
            }
        }
        n = s.pages.node_next(n);
    }
    assert_eq!(
        s.pages
            .node_page(s.pages.last_node())
            .usage()
            .hyperlink_set
            .used,
        s.cols() as usize
    );
}

// Zig: "Screen: scroll above hyperlink-dense row to fresh page".
#[test]
fn scroll_above_hyperlink_dense_row_to_fresh_page() {
    let mut s = dense_row();
    s.cursor_absolute(0, 1);
    s.cursor_scroll_above();
    assert_ne!(s.pages.first_node(), s.pages.last_node());
    check_links(&s);
    for x in 0..s.cols() {
        let c = s.pages.get_cell(Point::active(x, 4)).unwrap();
        let p = s.pages.node_page(c.node);
        // SAFETY: the live cell and the link looked up from it belong to p.
        unsafe {
            assert!((*c.cell).hyperlink());
            let id = p.lookup_hyperlink(c.cell).unwrap();
            assert_eq!(
                (*p.hyperlink_set_get(id)).uri.slice(p.mem()),
                format!("http://example.com/{x}").as_bytes()
            );
        }
    }
}

// Zig: "Screen: scroll above hyperlink-dense row to existing page".
#[test]
fn scroll_above_hyperlink_dense_row_to_existing_page() {
    let mut s = dense_row();
    s.test_write_string("\n\n");
    assert_ne!(s.pages.first_node(), s.pages.last_node());
    assert_eq!(pin(&s).node, s.pages.last_node());
    s.cursor_absolute(0, 0);
    assert_eq!(pin(&s).node, s.pages.first_node());
    s.cursor_scroll_above();
    check_links(&s);
}

// Zig: "Screen: clone copies semantic prompt state".
#[test]
fn clone_copies_semantic_prompt_state() {
    let mut s = init(10, 3, 0);
    s.cursor_set_semantic_content(SemanticContentSet::Prompt(PromptKind::Initial));
    s.semantic_prompt.click = semantic::SemanticClick::Cl(semantic::Click::Line);
    let copy = s.clone(Point::active(0, 0), None);
    assert!(copy.semantic_prompt.seen);
    assert_eq!(copy.semantic_prompt.click, s.semantic_prompt.click);
}

fn no_pull(s: &mut Screen, cols: u16, rows: u16, reflow: bool) {
    s.resize(Resize {
        cols,
        rows,
        reflow,
        pull_scrollback: false,
        prompt_redraw: Redraw::False,
    });
}

// Zig: "Screen: resize (no reflow) more rows no scrollback pull".
#[test]
fn resize_no_reflow_more_rows_no_scrollback_pull() {
    let mut s = init(7, 3, 2);
    let text = "1ABCD\n2EFGH\n3IJKL\n4ABCD\n5EFGH";
    s.test_write_string(text);
    assert_eq!(s.cursor.y, 2);
    no_pull(&mut s, 7, 10, false);
    assert_eq!(s.cursor.y, 2);
    assert_eq!(s.dump_string(Tag::Active, false), "3IJKL\n4ABCD\n5EFGH");
    assert_eq!(s.dump_string(Tag::Screen, false), text);
}

const WRAPPED: &str = "1AAAA\n2BBBB\n3CCCCDD\n4E";

// Zig: "Screen: resize more cols no scrollback pull".
#[test]
fn resize_more_cols_no_scrollback_pull() {
    let mut s = init(5, 3, 2);
    s.test_write_string(WRAPPED);
    assert_eq!(s.dump_string(Tag::Active, false), "3CCCC\nDD\n4E");
    no_pull(&mut s, 10, 3, true);
    assert_eq!((s.cursor.x, s.cursor.y), (2, 1));
    assert_eq!(s.dump_string(Tag::Active, false), "3CCCCDD\n4E");
    assert_eq!(s.dump_string(Tag::Screen, false), WRAPPED);
}

// Zig: "Screen: resize more cols no scrollback pull wrap straddles scrollback".
#[test]
fn resize_more_cols_no_scrollback_pull_wrap_straddles_scrollback() {
    let mut s = init(5, 3, 2);
    s.test_write_string("1AAAA\n2BBBBXX\n3C\n4D");
    assert_eq!(s.dump_string(Tag::Active, false), "XX\n3C\n4D");
    no_pull(&mut s, 10, 3, true);
    assert_eq!(s.cursor.y, 2);
    assert_eq!(s.dump_string(Tag::Active, false), "2BBBBXX\n3C\n4D");
}

// Zig: "Screen: resize more cols and rows no scrollback pull".
#[test]
fn resize_more_cols_and_rows_no_scrollback_pull() {
    let mut s = init(5, 3, 2);
    s.test_write_string(WRAPPED);
    no_pull(&mut s, 10, 5, true);
    assert_eq!(s.cursor.y, 1);
    assert_eq!(s.dump_string(Tag::Active, false), "3CCCCDD\n4E");
}

// Zig: "Screen: resize less cols no scrollback pull".
#[test]
fn resize_less_cols_no_scrollback_pull() {
    let mut s = init(10, 3, 2);
    s.test_write_string("0Z\n1AAAA\n2BBBBXX\n3C");
    no_pull(&mut s, 5, 3, true);
    assert_eq!(s.cursor.y, 2);
    assert_eq!(s.dump_string(Tag::Active, false), "2BBBB\nXX\n3C");
}

// Zig: "Screen: resize more cols bounded scrollback keeps viewport valid".
#[test]
fn resize_more_cols_bounded_scrollback_keeps_viewport_valid() {
    let mut s = init(2, 10, 10000);
    for _ in 0..30 {
        s.pages.grow();
    }
    s.cursor_reload();
    assert_eq!(s.pages.scrollbar().total, 40);
    for y in 0..40 {
        for x in 0..2 {
            let c = s.pages.get_cell(Point::screen(x, y)).unwrap();
            // SAFETY: the screen is exclusively owned and no page moves while writing.
            unsafe {
                (*c.row).set_wrap(y % 2 == 0);
                (*c.row).set_wrap_continuation(y % 2 == 1);
                *c.cell = Cell::init('A' as u32);
            }
        }
    }
    s.pages
        .scroll(PageScroll::Pin(sel_pin(&s, Point::screen(0, 28))));
    assert_eq!(s.pages.viewport_state(), Viewport::Pin);
    assert!(s.pages.get_bottom_right(Tag::Viewport).is_some());
    resize(&mut s, 4, 10, true);
    assert_eq!(s.cols(), 4);
    assert!(s.pages.scrollbar().total < 40);
    assert!(s.pages.viewport_is_active());
    assert!(s.pages.get_bottom_right(Tag::Viewport).is_some());
}

fn resize_refs(cols: u16, rows: u16, survives: bool) {
    let mut s = init(5, 3, 1000);
    set_cursor_bold(&mut s);
    s.start_hyperlink(URI, Some(b"resize")).unwrap();
    s.test_write_string("abc");
    let n = pin(&s).node;
    let id = serial(&s, n);
    assert_eq!(cursor_refs(&mut s), (4, 4));
    resize(&mut s, cols, rows, true);
    let new = pin(&s).node;
    assert_eq!(new == n && serial(&s, new) == id, survives);
    assert_eq!(cursor_refs(&mut s), (4, 4));
}

// Zig: "Screen: resize cursor references when node survives".
#[test]
fn resize_cursor_references_when_node_survives() {
    resize_refs(5, 4, true);
}

// Zig: "Screen: resize cursor references when node is replaced".
#[test]
fn resize_cursor_references_when_node_is_replaced() {
    resize_refs(10, 3, false);
}

// Zig: "Screen: resize more rows, less cols pulls scrollback like separate resizes".
#[test]
fn resize_more_rows_less_cols_pulls_scrollback_like_separate_resizes() {
    let mut s = init(5, 2, usize::MAX);
    s.test_write_string("1A\n2B\n3C\n");
    assert_eq!(s.dump_string(Tag::Viewport, false), "3C");
    assert_eq!(s.cursor.y, 1);
    resize(&mut s, 4, 4, true);
    assert_eq!(s.dump_string(Tag::Viewport, false), "1A\n2B\n3C");
    assert_eq!(s.cursor.y, 3);
}

// Zig: "Screen: hyperlink reuse".
#[test]
fn hyperlink_reuse() {
    let mut s = init(5, 5, 0);
    assert_eq!(s.cursor.hyperlink_id, 0);
    assert_eq!(page(&s).usage().hyperlink_set.used, 0);
    s.start_hyperlink(LINK, None).unwrap();
    let id = s.cursor.hyperlink_id;
    assert_ne!(id, 0);
    s.start_hyperlink(LINK, None).unwrap();
    assert_eq!(s.cursor.hyperlink_id, id);
    assert_eq!(page(&s).usage().hyperlink_set.used, 1);
    end_link(&mut s);
}

fn end_link(s: &mut Screen) {
    s.end_hyperlink();
    assert_eq!(s.cursor.hyperlink_id, 0);
    assert_eq!(page(s).usage().hyperlink_set.used, 0);
}

// Zig: "Screen: hyperlink cursor state on resize".
#[test]
fn hyperlink_cursor_state_on_resize() {
    let mut s = init(5, 10, 0);
    s.start_hyperlink(LINK, None).unwrap();
    assert_ne!(s.cursor.hyperlink_id, 0);
    assert_eq!(page(&s).usage().hyperlink_set.used, 1);
    resize(&mut s, 10, 10, true);
    assert_ne!(s.cursor.hyperlink_id, 0);
    assert_eq!(page(&s).usage().hyperlink_set.used, 1);
    end_link(&mut s);
}

// Zig: "Screen: cursorSetHyperlink OOM + URI too large for string alloc".
#[test]
fn cursor_set_hyperlink_oom_uri_too_large_for_string_alloc() {
    let mut s = init(80, 24, 0);
    let uri = vec![b'a'; Capacity::std().string_bytes as usize - 8];
    s.start_hyperlink(&uri, None).unwrap();
    let capacity = page(&s).hyperlink_capacity();
    let bytes = page(&s).capacity.string_bytes;
    for _ in 0..capacity * 2 {
        s.cursor_set_hyperlink().unwrap();
        if s.cursor.x >= s.cols() - 1 {
            s.cursor_down_or_scroll();
            s.cursor_horizontal_absolute(0);
        } else {
            s.cursor_right(1);
        }
    }
    assert!(capacity < page(&s).hyperlink_capacity());
    assert!(bytes < page(&s).capacity.string_bytes);
}

// Zig: "Screen: startHyperlink URI larger than the string alloc".
#[test]
fn start_hyperlink_uri_larger_than_the_string_alloc() {
    let mut s = init(80, 24, 0);
    let uri = vec![b'a'; Capacity::std().string_bytes as usize + 1];
    s.start_hyperlink(&uri, None).unwrap();
    let p = page(&s);
    assert!(p.capacity.string_bytes > Capacity::std().string_bytes);
    assert_eq!(p.usage().hyperlink_set.used, 1);
    // SAFETY: the cursor holds this link in the current page.
    unsafe {
        assert_eq!(
            (*p.hyperlink_set_get(s.cursor.hyperlink_id))
                .uri
                .slice(p.mem()),
            uri
        );
    }
}

fn check_cached(s: &Screen) {
    // SAFETY: the cursor pin tracks its row and column through page replacement.
    let pair = unsafe { pin(s).row_and_cell() };
    assert_eq!((s.cursor.page_row, s.cursor.page_cell), pair);
}

fn grow_cursor(styled: bool, linked: bool) {
    let mut s = init(5, 5, 0);
    if styled {
        set_cursor_bold(&mut s);
    }
    if linked {
        s.start_hyperlink(URI, None).unwrap();
    }
    s.test_write_string("1ABCD");
    assert_eq!(s.pages.first_node(), s.pages.last_node());
    assert_eq!(pin(&s).node, s.pages.first_node());
    let old = s.cursor.style;
    let check = |s: &mut Screen| {
        if styled {
            assert_eq!(s.cursor.style, old);
            assert_ne!(s.cursor.style_id, 0);
            assert_eq!(cursor_refs(s).0, 6);
        }
        if linked {
            assert_ne!(s.cursor.hyperlink_id, 0);
            assert_eq!(s.cursor.hyperlink.as_ref().unwrap().uri, URI);
            assert_eq!(page(s).usage().hyperlink_set.used, 1);
        }
    };
    check(&mut s);
    let new = s
        .increase_capacity(pin(&s).node, Some(IncreaseCapacity::GraphemeBytes))
        .unwrap();
    assert_eq!(pin(&s).node, new);
    check_cached(&s);
    check(&mut s);
}

// Zig: "Screen: increaseCapacity cursor style ref count preserved".
#[test]
fn increase_capacity_cursor_style_ref_count_preserved() {
    grow_cursor(true, false);
}

// Zig: "Screen: increaseCapacity cursor hyperlink ref count preserved".
#[test]
fn increase_capacity_cursor_hyperlink_ref_count_preserved() {
    grow_cursor(false, true);
}

// Zig: "Screen: increaseCapacity cursor with both style and hyperlink preserved".
#[test]
fn increase_capacity_cursor_with_both_style_and_hyperlink_preserved() {
    grow_cursor(true, true);
}

// Zig: "Screen: increaseCapacity non-cursor page returns early".
#[test]
fn increase_capacity_non_cursor_page_returns_early() {
    let mut s = init(80, 24, 10000);
    set_cursor_bold(&mut s);
    s.start_hyperlink(URI, None).unwrap();
    s.test_write_string("Hello");
    let old = s.cursor.style;
    let style = s.cursor.style_id;
    let link = s.cursor.hyperlink.clone();
    let id = s.cursor.hyperlink_id;
    let first = s.pages.first_node();
    assert_eq!(first, s.pages.last_node());
    assert_eq!(pin(&s).node, first);
    for _ in 0..=page(&s).capacity.rows - page(&s).size.rows {
        s.pages.grow();
    }
    let second = s.pages.last_node();
    assert_ne!(first, second);
    assert_eq!(pin(&s).node, s.pages.first_node());
    assert_ne!(pin(&s).node, second);
    let cap = s.pages.node_page(second).capacity.styles;
    let cursor_cap = page(&s).capacity.styles;
    let new = s
        .increase_capacity(second, Some(IncreaseCapacity::Styles))
        .unwrap();
    assert_eq!(s.pages.node_page(new).capacity.styles, cap * 2);
    assert_eq!(page(&s).capacity.styles, cursor_cap);
    assert_eq!(s.cursor.style, old);
    assert_eq!(s.cursor.style_id, style);
    assert_eq!(s.cursor.hyperlink, link);
    assert_eq!(s.cursor.hyperlink_id, id);
    assert_eq!(s.cursor.hyperlink.as_ref().unwrap().uri, URI);
}

// Zig: "Screen: cursorDown to page with insufficient capacity".
#[test]
fn cursor_down_to_page_with_insufficient_capacity() {
    let mut s = crossed();
    let new = pin(&s).node;
    fill_styles(&mut s, new);
    s.cursor_absolute(0, 0);
    set_cursor_bold(&mut s);
    assert!(s.cursor.style.flags.bold);
    assert_ne!(s.cursor.style_id, 0);
    for row in 0..s.rows() - 1 {
        s.cursor_absolute(0, row);
        let next = sel_pin(&s, Point::active(0, (row + 1).into()));
        if next.node != pin(&s).node {
            assert_eq!(next.node, new);
            s.cursor_down(1);
            assert_eq!(s.cursor.y, row + 1);
            assert!(s.cursor.style.flags.bold);
            return;
        }
    }
    panic!("no page boundary in active rows");
}

const LINES: &str = "line1\nline2\nline3\nline4\nline5";

// Zig: "Screen setAttribute increases capacity when style map is full".
#[test]
fn set_attribute_increases_capacity_when_style_map_is_full() {
    let mut s = init(10, 5, 10);
    s.test_write_string(LINES);
    let n = pin(&s).node;
    let capacity = page(&s).capacity.styles;
    fill_styles(&mut s, n);
    set_cursor_bold(&mut s);
    assert!(s.cursor.style.flags.bold);
    assert_ne!(s.cursor.style_id, 0);
    assert!(page(&s).capacity.styles > capacity || pin(&s).node != n);
}

fn max_styles(s: &mut Screen) {
    while page(s).capacity.styles < u16::MAX {
        s.increase_capacity(pin(s).node, Some(IncreaseCapacity::Styles))
            .unwrap();
    }
    assert_eq!(page(s).capacity.styles, u16::MAX);
    let n = pin(s).node;
    fill_styles(s, n);
}

// Zig: "Screen setAttribute splits page on OutOfSpace at max styles".
#[test]
fn set_attribute_splits_page_on_out_of_space_at_max_styles() {
    let mut s = init(10, 10, 0);
    s.test_write_string(LINES);
    let original = pin(&s).node;
    max_styles(&mut s);
    let before = pin(&s).node;
    set_cursor_bold(&mut s);
    assert!(s.cursor.style.flags.bold);
    assert_ne!(s.cursor.style_id, 0);
    check_cached(&s);
    assert!(pin(&s).node != before || s.pages.total_pages() > 1 || pin(&s).node != original);
}

// Zig: "Screen clonePartialRowGrowCapacity into a page with a full style set".
#[test]
fn clone_partial_row_grow_capacity_into_a_page_with_a_full_style_set() {
    let mut src = Page::init(Capacity {
        styles: 8,
        ..Capacity::new(10, 1)
    });
    for x in 0..10 {
        let (row, c) = src.get_row_and_cell(x, 0);
        let style = Style::default().with_attribute(if x % 2 == 0 {
            Attribute::Bold
        } else {
            Attribute::Italic
        });
        let mem = src.mem();
        // SAFETY: x is in bounds and the new style reference is owned by this cell.
        unsafe {
            *c = Cell::init('A' as u32 + x as u32);
            (*c).set_style_id(src.styles().add(mem, style).unwrap());
            (*row).set_styled(true);
        }
    }
    for (rows, split) in [(10, true), (1, false)] {
        let mut s = init(10, rows, 0);
        s.cursor_absolute(0, rows - 1);
        set_cursor_bold(&mut s);
        max_styles(&mut s);
        let dst = pin(&s);
        let tracked = s.pages.track_pin(dst);
        // SAFETY: dst is live, src is independent and both rows have ten columns.
        let result = unsafe {
            s.clone_partial_row_grow_capacity(
                dst.node,
                dst.y() as usize,
                &src,
                src.get_row(0),
                0,
                10,
            )
        };
        // SAFETY: this pin is tracked across the operation and has not been freed.
        let after = unsafe { *tracked };
        s.pages.untrack_pin(tracked);
        assert_eq!(after.node, result);
        assert_eq!(result != dst.node, split);
        assert_eq!(s.pages.total_pages(), if split { 2 } else { 1 });
        assert_eq!(result, pin(&s).node);
        assert!(s.cursor.style.flags.bold);
        assert_ne!(s.cursor.style_id, 0);
        s.assert_integrity();
        let p = page(&s);
        p.verify_integrity().unwrap();
        for x in 0..10 {
            // SAFETY: the tracked destination row and this column are in bounds.
            let cell = unsafe { *p.get_row_and_cell(x, after.y() as usize).1 };
            assert_eq!(cell.codepoint(), 'A' as u32 + x as u32);
            let bold = x % 2 == 0;
            if !bold && !split {
                assert_eq!(cell.style_id(), 0);
                continue;
            }
            assert_ne!(cell.style_id(), 0);
            // SAFETY: the verified page owns this cell's non-default style.
            let style = unsafe { *p.style_by_id(cell.style_id()) };
            assert_eq!(style.flags.bold, bold);
            assert_eq!(style.flags.italic, !bold);
        }
    }
}

fn mark(s: &mut Screen, y: u32) {
    let c = s.pages.get_cell(Point::active(0, y)).unwrap();
    // SAFETY: the screen is exclusively borrowed and the row is live.
    unsafe {
        (*c.row).set_wrap(true);
        (*c.row).set_wrap_continuation(true);
        (*c.row).set_semantic_prompt(RowSemanticPrompt::Prompt);
    }
}

fn check_metadata(s: &Screen, y: u32) {
    let c = s.pages.get_cell(Point::active(0, y)).unwrap();
    // SAFETY: no mutation since the row lookup.
    let row = unsafe { *c.row };
    assert!(!row.wrap());
    assert!(!row.wrap_continuation());
    assert_eq!(row.semantic_prompt(), RowSemanticPrompt::None);
}

// Zig: "Screen: cursorScrollRegionUp recycled row has default metadata".
#[test]
fn cursor_scroll_region_up_recycled_row_has_default_metadata() {
    let mut s = five();
    mark(&mut s, 0);
    s.cursor_absolute(1, 2);
    s.cursor_scroll_region_up(2);
    check_metadata(&s, 2);
    assert_eq!(s.dump_string(Tag::Screen, false), SHIFTED);
}

// Zig: "Screen: cursorScrollRegionUp cross-page recycled row has default metadata".
#[test]
fn cursor_scroll_region_up_cross_page_recycled_row_has_default_metadata() {
    let mut s = spanning();
    mark(&mut s, 3);
    s.cursor_absolute(0, 3);
    s.cursor_scroll_region_up(2);
    check_metadata(&s, 3);
    assert_eq!(s.dump_string(Tag::Viewport, false), "1A\n3C\n4D\n\n5E");
}

// Zig: "Screen: cursorScrollAbove cross-page recycled row has default metadata".
#[test]
fn cursor_scroll_above_cross_page_recycled_row_has_default_metadata() {
    let mut s = spanning();
    s.cursor_absolute(0, 1);
    assert_eq!(pin(&s).node, s.pages.first_node());
    assert_ne!(s.pages.first_node(), s.pages.last_node());
    mark(&mut s, 2);
    s.cursor_scroll_above();
    check_metadata(&s, 1);
    assert_eq!(s.dump_string(Tag::Viewport, false), "2B\n\n3C\n4D\n5E");
}

// Zig: "Screen: cursorDownScroll no scrollback recycled row has default metadata".
#[test]
fn cursor_down_scroll_no_scrollback_recycled_row_has_default_metadata() {
    let mut s = init(5, 3, 0);
    s.test_write_string(THREE);
    mark(&mut s, 0);
    s.cursor_absolute(0, 2);
    s.cursor_down_scroll();
    check_metadata(&s, 2);
}

// Zig: "Screen: cursorDownScroll single row no scrollback resets metadata".
#[test]
fn cursor_down_scroll_single_row_no_scrollback_resets_metadata() {
    let mut s = init(5, 1, 0);
    s.test_write_string("1ABCD");
    mark(&mut s, 0);
    s.cursor_down_scroll();
    check_metadata(&s, 0);
}

// Zig: "Screen: selectLine does not join lines across a recycled row".
#[test]
fn select_line_does_not_join_lines_across_a_recycled_row() {
    let mut s = init(6, 5, 0);
    s.test_write_string("AAAAAAA");
    s.cursor_absolute(0, 2);
    s.cursor_scroll_region_up(2);
    s.cursor_absolute(0, 2);
    s.test_write_string("world");
    s.cursor_absolute(0, 3);
    s.test_write_string("hello");
    let sel = s
        .select_line(SelectLine::new(sel_pin(&s, Point::active(0, 2))))
        .unwrap();
    assert_eq!(s.selection_string(&sel, false), "world");
}

fn prune_screen() -> Screen {
    let mut s = init(10, 3, usize::MAX);
    s.pages.set_max_lines(Some(0));
    for _ in 0..=page(&s).capacity.rows {
        s.test_write_string("x\n");
    }
    s.test_write_string("x");
    assert_ne!(s.pages.first_node(), s.pages.last_node());
    s.cursor_absolute(0, 0);
    assert_eq!(pin(&s).node, s.pages.first_node());
    s
}

// Zig: "Screen: scrollClear cursor page pruned keeps per-page style id".
#[test]
fn scroll_clear_cursor_page_pruned_keeps_per_page_style_id() {
    let mut s = prune_screen();
    set_cursor_bold(&mut s);
    assert_ne!(s.cursor.style_id, 0);
    let first = s.pages.first_node();
    s.scroll_clear();
    assert_ne!(pin(&s).node, first);
    assert_ne!(s.cursor.style_id, 0);
    assert!(cursor_refs(&mut s).0 > 0);
    assert!(!pin(&s).garbage);
    s.test_write_string("y");
    let c = s.pages.get_cell(Point::active(0, 0)).unwrap();
    // SAFETY: nothing has changed since the lookup.
    let id = unsafe { (*c.cell).style_id() };
    assert_ne!(id, 0);
    // SAFETY: this cell holds a non-default style on its own page.
    assert!(unsafe { (*s.pages.node_page(c.node).style_by_id(id)).flags.bold });
}

// Zig: "Screen: scrollClear cursor page pruned keeps per-page hyperlink id".
#[test]
fn scroll_clear_cursor_page_pruned_keeps_per_page_hyperlink_id() {
    let mut s = prune_screen();
    s.start_hyperlink(LINK, None).unwrap();
    assert_ne!(s.cursor.hyperlink_id, 0);
    let first = s.pages.first_node();
    s.scroll_clear();
    assert_ne!(pin(&s).node, first);
    assert_ne!(s.cursor.hyperlink_id, 0);
    assert!(cursor_refs(&mut s).1 > 0);
    assert!(!pin(&s).garbage);
    s.test_write_string("y");
    let c = s.pages.get_cell(Point::active(0, 0)).unwrap();
    // SAFETY: no mutation since the cell lookup.
    assert!(unsafe { (*c.cell).hyperlink() });
}
