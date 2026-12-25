//! Additional inline tests from ScreenSet.zig and Terminal.zig 1.1.0.

use super::tests::bg_rgb_at;
use super::tests_1_1::{at, term};
use super::tests_1_1_rows::{active, clear_dirty, grapheme, is_dirty, node, term_sb, verify_pages};
use super::tests_print_slice::{cursor_page, start_link};
use super::*;
use crate::color::Rgb;
use crate::csi::EraseDisplay;
use crate::page::{Capacity, ContentTag, GRAPHEME_MAX_LEN, Wide};
use crate::point::{Point, Tag};
use crate::sgr::Attribute;
use crate::stream::{Stream, TerminalHandler};

// Zig: "ScreenSet generations".
#[test]
fn screen_set_generations() {
    use ScreenKey::{Alternate, Primary};
    let mut set = ScreenSet::new(Default::default());
    assert_eq!(set.generation(Primary), 0);
    assert_eq!(set.generation(Alternate), 0);
    set.remove(Alternate);
    assert_eq!(set.generation(Alternate), 0);
    set.get_init(Alternate, Default::default());
    assert_eq!(set.generation(Alternate), 0);
    let generation = set.generation(Alternate);
    set.remove(Alternate);
    assert_eq!(set.generation(Alternate), generation.wrapping_add(1));
    set.get_init(Alternate, Default::default());
    assert_eq!(set.generation(Alternate), generation.wrapping_add(1));
    assert_eq!(set.generation(Primary), 0);
}

fn feed_lines(t: &mut Terminal, n: usize) {
    for _ in 0..n {
        t.linefeed();
    }
}

fn history() -> (Terminal, usize) {
    let mut t = term_sb(80, 3, usize::MAX);
    let rows = cursor_page(&t).capacity.rows as usize;
    feed_lines(&mut t, 4 * rows);
    (t, rows)
}

// Zig: "Terminal forwards optional scrollback limits" and "Screen forwards
// optional scrollback limits".
#[test]
fn options_forward_optional_scrollback_limits() {
    let mut t = Terminal::new(Options {
        max_scrollback_bytes: None,
        max_scrollback_lines: Some(123),
        ..Options::default()
    })
    .unwrap();
    let s = t.screen();
    assert_eq!(s.pages.explicit_max_size(), usize::MAX);
    assert_eq!(s.pages.explicit_max_lines(), 123);
    assert!(!s.no_scrollback);

    // The line limit applies on its own: at least one page, dropped by the page.
    let rows = cursor_page(&t).capacity.rows as usize;
    feed_lines(&mut t, 4 * rows);
    let history = t.screen().pages.total_rows() - t.rows as usize;
    assert!((1..=2 * rows).contains(&history), "{history} of {rows}");
}

// Zig: the defaults of `Terminal.Options`.
#[test]
fn default_scrollback_limits() {
    let t = Terminal::new(Options::default()).unwrap();
    assert_eq!(t.screen().pages.explicit_max_size(), 10_000);
    assert_eq!(t.screen().pages.explicit_max_lines(), usize::MAX);
}

// Zig: "Terminal setScrollbackMaxBytes".
#[test]
fn set_scrollback_max_bytes() {
    let (mut t, rows) = history();
    let old = t.screen().pages.page_size_bytes();
    t.set_scrollback_max_bytes(Some(1));
    let p = &t.screen().pages;
    assert_eq!(p.explicit_max_size(), 1);
    assert!(p.page_size_bytes() < old);
    assert!(p.page_size_bytes() <= p.max_size());
    assert!(!t.screen().no_scrollback);
    t.set_scrollback_max_bytes(Some(0));
    let p = &t.screen().pages;
    assert_eq!(p.explicit_max_size(), 0);
    assert!(t.screen().no_scrollback);
    assert_eq!(p.total_rows(), t.rows as usize);
    assert!(p.viewport_is_active());
    feed_lines(&mut t, rows);
    assert_eq!(t.screen().pages.total_rows(), t.rows as usize);
    t.set_scrollback_max_bytes(None);
    assert_eq!(t.screen().pages.explicit_max_size(), usize::MAX);
    assert!(!t.screen().no_scrollback);
    feed_lines(&mut t, rows);
    assert!(t.screen().pages.total_rows() > t.rows as usize);
}

// Zig: "Terminal setScrollbackMaxLines".
#[test]
fn set_scrollback_max_lines() {
    let (mut t, rows) = history();
    let old = t.screen().pages.total_rows();
    t.set_scrollback_max_lines(Some(rows));
    let p = &t.screen().pages;
    assert_eq!(p.explicit_max_lines(), rows);
    assert!(p.total_rows() < old);
    assert!(p.total_rows() - t.rows as usize <= p.max_lines());
    let limited = p.total_rows();
    t.set_scrollback_max_lines(None);
    assert_eq!(t.screen().pages.explicit_max_lines(), usize::MAX);
    assert_eq!(t.screen().pages.total_rows(), limited);
    feed_lines(&mut t, 3 * rows);
    assert!(t.screen().pages.total_rows() - t.rows as usize > rows);
}

fn check_link(t: &Terminal, pt: Point, uri: &[u8]) {
    let c = t.screen().pages.get_cell(pt).unwrap();
    let p = t.screen().pages.node_page(c.node);
    // SAFETY: the cell and the link looked up from it are in the same live page.
    unsafe {
        assert!((*c.cell).hyperlink());
        let id = p.lookup_hyperlink(c.cell).unwrap();
        assert_eq!((*p.hyperlink_set_get(id)).uri.slice(p.mem()), uri);
    }
}

// Zig: "Terminal: linefeed on single row screen prunes cursor page".
#[test]
fn linefeed_on_single_row_screen_prunes_cursor_page() {
    let mut t = term(3, 1);
    t.set_scrollback_max_lines(Some(0));
    t.set_attribute(Attribute::Bold);
    let uri = b"http://example.com";
    start_link(&mut t, uri, None);
    for _ in 0..103 {
        t.print('a' as u32);
    }
    t.resize(80, 1);
    let s = t.screen();
    assert_eq!(node(&t, 0), s.pages.first_node());
    let p = cursor_page(&t);
    assert!(p.capacity.rows as usize > s.pages.max_lines());
    let x = s.cursor.x;
    let scrolls = p.capacity.rows - p.size.rows + 1;
    feed_lines(&mut t, scrolls.into());
    assert_eq!(t.screen().pages.total_rows(), 1);
    assert_eq!(t.screen().cursor.x, x);
    // SAFETY: the screen tracks the cursor pin across pruning.
    assert!(!unsafe { (*t.screen().cursor.page_pin).garbage });
    t.print('b' as u32);
    let pt = active(x, 0);
    let c = at(&t, pt).cell;
    assert_eq!(c.codepoint(), 'b' as u32);
    assert_ne!(c.style_id(), 0);
    // SAFETY: the single active row is on the cursor page.
    assert!(unsafe { (*cursor_page(&t).style_by_id(c.style_id())).flags.bold });
    check_link(&t, pt, uri);
}

// Zig: "Terminal setScrollback only affects primary screen".
#[test]
fn set_scrollback_only_affects_primary_screen() {
    let mut t = term(80, 3);
    t.switch_screen(ScreenKey::Alternate);
    t.set_scrollback_max_bytes(Some(123));
    t.set_scrollback_max_lines(Some(456));
    let p = t.screens.get(ScreenKey::Primary).unwrap();
    let a = t.screens.get(ScreenKey::Alternate).unwrap();
    assert_eq!(p.pages.explicit_max_size(), 123);
    assert_eq!(p.pages.explicit_max_lines(), 456);
    assert!(!p.no_scrollback);
    assert_eq!(a.pages.explicit_max_size(), 0);
    assert_eq!(a.pages.explicit_max_lines(), usize::MAX);
    assert!(a.no_scrollback);
    assert!(std::ptr::eq(a, t.screen()));
}

// Zig: "Terminal: caps zero-width codepoints attached to one cell".
#[test]
fn caps_zero_width_codepoints_attached_to_one_cell() {
    let mut t = term(2, 2);
    t.modes.set(Mode::GraphemeCluster, false);
    t.print('A' as u32);
    let capacity = cursor_page(&t).capacity.grapheme_bytes;
    for _ in 0..GRAPHEME_MAX_LEN * 4 {
        t.print(0x301);
    }
    assert_eq!(
        grapheme(&t, Point::screen(0, 0)).unwrap().len(),
        GRAPHEME_MAX_LEN
    );
    assert_eq!(cursor_page(&t).capacity.grapheme_bytes, capacity);
}

fn check_wide(t: &Terminal, pt: Point, base: u32, marks: &[u32]) {
    let c = at(t, pt).cell;
    assert_eq!(c.codepoint(), base);
    assert_eq!(c.wide(), Wide::Wide);
    assert!(c.has_grapheme());
    assert_eq!(grapheme(t, pt).unwrap(), marks);
}

// Zig: "Terminal: VS16 widening when the spacer tail grows the page".
#[test]
fn vs16_widening_when_the_spacer_tail_grows_the_page() {
    let mut t = term(20, 10);
    t.modes.set(Mode::GraphemeCluster, true);
    start_link(&mut t, b"http://example.com", None);
    while cursor_page(&t).hyperlink_cells_free() != 1 {
        t.print('x' as u32);
    }
    let x = t.screen().cursor.x;
    let y = t.screen().cursor.y;
    t.print('#' as u32);
    t.print(0xfe0f);
    check_wide(&t, active(x, y), '#' as u32, &[0xfe0f]);
    assert_eq!(at(&t, active(x + 1, y)).cell.wide(), Wide::SpacerTail);
}

fn last_row(extra: u16) -> Terminal {
    let c = Capacity::std();
    let mut t = term(c.cols, c.rows);
    t.modes.set(Mode::GraphemeCluster, true);
    t.cursor_down((c.rows - 1).into());
    for _ in c.rows..cursor_page(&t).capacity.rows + extra {
        t.index();
    }
    t
}

// Zig: "Terminal: grapheme transfer when widening wraps to a page without grapheme capacity".
#[test]
fn grapheme_transfer_when_widening_wraps_to_a_page_without_grapheme_capacity() {
    let mut t = last_row(1);
    let p = &mut t.screen_mut().pages;
    assert_ne!(p.first_node(), p.last_node());
    assert!(p.compact(p.last_node()).is_some());
    assert_eq!(p.node_page(p.last_node()).capacity.grapheme_bytes, 0);
    // Direct compaction updates tracked pins, but the screen still caches
    // the old row and cell. Reload before moving marks the old row dirty.
    t.screen_mut().cursor_reload();
    t.set_cursor_pos((t.rows - 1).into(), t.cols.into());
    for cp in [0x2764, 0x200d, 0x1f44d] {
        t.print(cp);
    }
    let p = &t.screen().pages;
    assert!(p.node_page(p.last_node()).capacity.grapheme_bytes > 0);
    assert_eq!(node(&t, t.rows - 1), p.last_node());
    check_wide(&t, active(0, t.rows - 1), 0x2764, &[0x200d, 0x1f44d]);
}

// Zig: "Terminal: print Devanagari grapheme should be wide on next page".
#[test]
fn print_devanagari_grapheme_should_be_wide_on_next_page() {
    let mut t = last_row(0);
    let x = t.cols - 1;
    let y = t.rows - 1;
    t.cursor_right(x.into());
    assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (x, y));
    for cp in [0x915, 0x94d, 0x200d] {
        t.print(cp);
    }
    assert_eq!(t.screen().cursor.x, x);
    assert!(t.screen().cursor.pending_wrap);
    t.print(0x937);
    assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (2, y));
    assert!(!t.screen().cursor.pending_wrap);
    let old = at(&t, active(x, y - 1)).cell;
    assert_eq!(old.codepoint(), 0);
    assert!(!old.has_grapheme());
    assert_eq!(old.wide(), Wide::SpacerHead);
    check_wide(&t, active(0, y), 0x915, &[0x94d, 0x200d, 0x937]);
    assert_eq!(at(&t, active(1, y)).cell.wide(), Wide::SpacerTail);
}

// Zig: "Terminal: index bottom of scroll region with top margin and background SGR".
#[test]
fn index_bottom_of_scroll_region_with_top_margin_and_background_sgr() {
    let mut t = term(5, 5);
    t.print_string("1\n2\n3\n4\n5");
    t.set_top_and_bottom_margin(2, 4);
    t.set_cursor_pos(4, 1);
    t.set_attribute(Attribute::DirectColorBg(Rgb::new(255, 0, 0)));
    t.index();
    assert_eq!(t.plain_string(), "1\n3\n4\n\n5");
    assert_eq!(t.screen().cursor.y, 3);
    for x in 0..t.cols {
        assert_eq!(bg_rgb_at(&t, x, 3), (ContentTag::BgColorRgb, (255, 0, 0)));
    }
}

fn check_screen(t: &Terminal, text: &str) {
    assert_eq!(t.plain_string(), text);
    assert_eq!(t.screen().dump_string(Tag::Screen, false), text);
}

// Zig: "Terminal: index bottom of alt screen full region".
#[test]
fn index_bottom_of_alt_screen_full_region() {
    let mut t = term(5, 3);
    t.switch_screen_mode(SwitchScreenMode::M1049, true);
    t.print_string("A\nB\nC");
    t.index();
    t.carriage_return();
    t.print('D' as u32);
    check_screen(&t, "B\nC\nD");
    t.switch_screen_mode(SwitchScreenMode::M1049, false);
    assert_eq!(t.plain_string(), "");
}

// Zig: "Terminal: index bottom of alt screen top region".
#[test]
fn index_bottom_of_alt_screen_top_region() {
    let mut t = term(5, 5);
    t.switch_screen_mode(SwitchScreenMode::M1049, true);
    t.print_string("1\n2\n3\n4\n5");
    t.set_top_and_bottom_margin(1, 4);
    t.set_cursor_pos(4, 1);
    t.index();
    t.print('X' as u32);
    check_screen(&t, "2\n3\n4\nX\n5");
}

// Zig: "Terminal: scrollUp top region no scrollback".
#[test]
fn scroll_up_top_region_no_scrollback() {
    let mut t = term_sb(5, 5, 0);
    t.print_string("A\nB\nC\nD\nE");
    t.set_top_and_bottom_margin(1, 3);
    t.scroll_up(1);
    check_screen(&t, "B\nC\n\nD\nE");
}

// Zig: "Terminal: deleteChars preserves background sgr".
#[test]
fn delete_chars_preserves_background_sgr() {
    let mut t = term(10, 10);
    t.print_string("ABC123");
    t.set_cursor_pos(1, 3);
    t.set_attribute(Attribute::DirectColorBg(Rgb::new(255, 0, 0)));
    t.delete_chars(2);
    assert_eq!(t.plain_string(), "AB23");
    for x in t.cols - 2..t.cols {
        assert_eq!(bg_rgb_at(&t, x, 0), (ContentTag::BgColorRgb, (255, 0, 0)));
    }
}

// Zig: "Terminal: eraseDisplay complete then wide char at right edge".
#[test]
fn erase_display_complete_then_wide_char_at_right_edge() {
    let mut t = term(5, 5);
    t.erase_display(EraseDisplay::Complete, false);
    t.set_cursor_pos(1, 5);
    t.print(0x6f22);
    verify_pages(&t);
    t.erase_display(EraseDisplay::Complete, false);
    verify_pages(&t);
    assert_eq!(at(&t, active(4, 0)).cell.wide(), Wide::Narrow);
    t.set_cursor_pos(1, 5);
    t.print(0x263a);
    t.print(0xfe0f);
    verify_pages(&t);
    t.erase_display(EraseDisplay::Complete, false);
    verify_pages(&t);
}

// Zig: "Terminal: eraseDisplay complete twice leaves blank rows undirtied".
#[test]
fn erase_display_complete_twice_leaves_blank_rows_undirtied() {
    let mut t = term(5, 3);
    t.print_string("ABC");
    t.erase_display(EraseDisplay::Complete, false);
    clear_dirty(&mut t);
    t.flags.dirty = Dirty::default();
    t.erase_display(EraseDisplay::Complete, false);
    assert!(!is_dirty(&t, active(0, 0)));
    assert!(t.flags.dirty.clear);
}

// Zig: "Terminal: kitty dirty changes on scrollback erase and limits".
#[test]
fn kitty_dirty_changes_on_scrollback_erase_and_limits() {
    let mut t = term(10, 10);
    let dirty = t.screen().kitty_images.dirty;
    t.erase_display(EraseDisplay::Scrollback, false);
    assert_ne!(t.screen().kitty_images.dirty, dirty);
    let dirty = t.screen().kitty_images.dirty;
    t.set_scrollback_max_lines(Some(100));
    assert_ne!(t.screen().kitty_images.dirty, dirty);
    let dirty = t.screen().kitty_images.dirty;
    t.set_scrollback_max_bytes(Some(0));
    assert_ne!(t.screen().kitty_images.dirty, dirty);
}

// Zig: "Terminal: kitty dirty differs across screen switch".
#[test]
fn kitty_dirty_differs_across_screen_switch() {
    let mut t = term(10, 10);
    t.screen_mut().kitty_images.mark_dirty();
    t.screen_mut().kitty_images.mark_dirty();
    let primary = t.screen().kitty_images.dirty;
    t.switch_screen(ScreenKey::Alternate);
    let alt = t.screen().kitty_images.dirty;
    assert_ne!(alt, primary);
    t.switch_screen(ScreenKey::Primary);
    assert_ne!(t.screen().kitty_images.dirty, primary);
    assert_ne!(t.screen().kitty_images.dirty, alt);
}

// Zig: "Terminal: fullReset changes kitty dirty".
#[test]
fn full_reset_changes_kitty_dirty() {
    let mut t = term(10, 10);
    let dirty = t.screen().kitty_images.dirty;
    t.full_reset();
    assert_ne!(t.screen().kitty_images.dirty, dirty);
}

// Zig: "Terminal: resize without scrollback pull".
#[test]
fn resize_without_scrollback_pull() {
    let mut t = term(5, 3);
    t.flags.resize_pull_scrollback = false;
    t.full_reset();
    assert!(!t.flags.resize_pull_scrollback);
    t.print_string("1\n2\n3\n4\n5");
    t.resize(5, 5);
    assert_eq!(t.screen().cursor.y, 2);
    assert_eq!(t.plain_string(), "3\n4\n5");
}

fn fill_links(stream: &mut Stream<TerminalHandler>, rows: u16) {
    let mut paused = std::ptr::null_mut();
    for i in 0.. {
        let t = &mut stream.handler.terminal;
        // SAFETY: the cursor points at a live page. No reference is retained
        // across feed, which may replace that page as the link set grows.
        unsafe {
            let page = t.screen().cursor_page();
            if paused != page {
                (*page).pause_integrity_checks(true);
                paused = page;
            }
            let links = (*page).usage().hyperlink_set;
            if (*page).capacity.hyperlink_bytes == u16::MAX && links.used + 1 == links.capacity {
                break;
            }
        }
        assert!(i < usize::from(rows) * 80);
        stream.feed(format!("\x1b]8;;http://old/{i}\x1b\\o\x1b]8;;\x1b\\").as_bytes());
    }
}

fn link_count(t: &Terminal) -> usize {
    let pages = &t.screen().pages;
    let mut n = pages.first_node();
    let mut count = 0;
    while !n.is_null() {
        count += pages.node_page(n).hyperlink_count();
        n = pages.node_next(n);
    }
    count
}

// Zig: "Terminal: row shift into a page with a full hyperlink set".
#[test]
fn row_shift_into_a_page_with_a_full_hyperlink_set() {
    let page_rows = Capacity::std().adjust_cols(80).unwrap().rows;
    // The full page is either above or below the row of new links.
    for (seq, above, delta, tall, discard) in [
        ("\x1b[1;1H\x1b[M", true, -1, false, None),
        ("\x1b[2;24r\x1b[24;1H\n", true, -1, false, None),
        ("\x1b[S", true, -1, true, None),
        ("\x1b[1;1H\x1b[L", false, 1, false, Some(23)),
        ("\x1b[1;2r\x1b[2;1H\n", false, 0, false, None),
    ] {
        let t = if tall {
            term_sb(80, page_rows + 10, 0)
        } else {
            term_sb(80, 24, usize::MAX)
        };
        let mut stream = Stream::new(TerminalHandler::new(t));
        for fill in [above, !above] {
            if fill {
                if tall {
                    stream.feed(b"\x1b[2;1H");
                }
                fill_links(&mut stream, page_rows);
                if above {
                    stream.feed(b"\r\n");
                }
            } else {
                if tall {
                    let p = &stream.handler.terminal.screen().pages;
                    let y = p.node_page(p.first_node()).size.rows + 1;
                    stream.feed(format!("\x1b[{y};1H").as_bytes());
                } else {
                    let p = &mut stream.handler.terminal.screen_mut().pages;
                    // SAFETY: the first node is live and exclusively accessible.
                    unsafe {
                        p.node_data_mut(p.first_node()).pause_integrity_checks(true);
                    }
                    while stream.handler.terminal.screen().pages.total_pages() == 1 {
                        stream.feed(b"\r\n");
                    }
                    if !above {
                        stream.feed(b"\x1b[1A");
                    }
                }
                for x in 0..80 {
                    stream.feed(format!("\x1b]8;;http://new/{x}\x1b\\n").as_bytes());
                }
                stream.feed(b"\x1b]8;;\x1b\\\r\n");
            }
        }
        let t = &stream.handler.terminal;
        let pages = &t.screen().pages;
        assert_eq!(pages.total_pages(), 2);
        let first = pages.first_node();
        let src = if above {
            Pin::at(pages.last_node())
        } else {
            Pin::with(first, pages.node_page(first).size.rows - 1, 0)
        };
        let y = pages.point_from_pin(Tag::Active, src).unwrap().coord.y;
        assert!(y >= 2);
        let mut before = link_count(t);
        if let Some(row) = discard {
            for x in 0..80 {
                if at(t, active(x, row)).cell.hyperlink() {
                    before -= 1;
                }
            }
        }
        stream.feed(b"\x1b[1m");
        stream.feed(seq.as_bytes());
        let t = &stream.handler.terminal;
        assert!(t.screen().cursor.style.flags.bold);
        assert_ne!(t.screen().cursor.style_id, 0);
        t.screen().assert_integrity();
        assert_eq!(t.screen().pages.total_pages(), 3);
        let dst = u16::try_from(y.checked_add_signed(delta).unwrap()).unwrap();
        for x in 0..80 {
            let pt = active(x, dst);
            assert_ne!(t.screen().pages.pin(pt).unwrap().node, src.node);
            assert_eq!(at(t, pt).cell.codepoint(), 'n' as u32);
            check_link(t, pt, format!("http://new/{x}").as_bytes());
        }
        verify_pages(t);
        assert_eq!(link_count(t), before);
    }
}
