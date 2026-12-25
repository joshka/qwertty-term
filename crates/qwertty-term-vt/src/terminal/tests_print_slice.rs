//! Ports of the `printSlice` tests in `Terminal.zig` 1.1.0. Each one compares
//! [`Terminal::print_slice`] with [`Terminal::print`] on the same input. Each
//! test names its Zig original.

use super::tests::SplitMix64;
use super::tests_1_1::{at, term};
use super::*;
use crate::charsets::Slots;
use crate::csi::EraseDisplay;
use crate::kitty::unicode::PLACEHOLDER;
use crate::page::hyperlink::EntryId;
use crate::page::{Cell, Page};
use crate::point::Point;
use crate::sgr::Attribute;

const LINK: &[u8] = b"http://example.com";

type Setup<'a> = &'a dyn Fn(&mut Terminal);

pub(super) fn start_link(t: &mut Terminal, uri: &[u8], id: Option<&[u8]>) {
    t.screen_mut().start_hyperlink(uri, id).unwrap();
}

pub(super) fn cursor_page(t: &Terminal) -> &Page {
    // SAFETY: the cursor's page is live for as long as the terminal is not
    // changed, which the borrow rules out.
    unsafe { &*t.screen().cursor_page() }
}

/// The references to a link in its page.
///
/// # Safety
/// The page and the ID must be live.
unsafe fn link_refs(page: *mut Page, id: crate::page::hyperlink::Id) -> usize {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let mem = (*page).mem();
        (*page).hyperlink_set_mut().ref_count(mem, id).into()
    }
}

/// The style of a cell, if it isn't the default.
///
/// # Safety
/// The page must be live and own the cell.
unsafe fn style_of(page: *mut Page, cell: &Cell) -> Option<crate::page::style::Style> {
    if cell.style_id() == 0 {
        return None;
    }
    // SAFETY: guaranteed by the caller; the cell holds a reference.
    unsafe {
        let mem = (*page).mem();
        Some(*(*page).styles().get(mem, cell.style_id()))
    }
}

/// What a page says about the link of one of its cells: the ID and URI, and the
/// reference count.
fn link_of(page: *mut Page, cell: *const Cell) -> Option<(Option<Vec<u8>>, Vec<u8>, usize)> {
    // SAFETY: the callers pass a cell of the page.
    unsafe {
        let id = (*page).lookup_hyperlink(cell)?;
        let entry = &*(*page).hyperlink_set_get(id);
        let explicit = match entry.id {
            EntryId::Explicit(id) => Some(id.slice((*page).mem()).to_vec()),
            EntryId::Implicit(_) => None,
        };
        let uri = entry.uri.slice((*page).mem()).to_vec();
        Some((explicit, uri, link_refs(page, id)))
    }
}

/// Require the same cursor, and on every row, scrollback included, the same
/// cells, row flags, styles, graphemes and links. Style IDs are compared by the
/// style they stand for, since pages number them. Reference counts are compared
/// exactly: one that is too high shows no other sign.
#[track_caller]
fn assert_same(a: &Terminal, b: &Terminal, context: &dyn std::fmt::Debug) {
    assert_same_rows(a, b, usize::MAX, context);
    verify_pages(a);
    verify_pages(b);
}

/// [`assert_same`] for the last `count` rows, without verifying the pages.
#[track_caller]
fn assert_same_rows(a: &Terminal, b: &Terminal, count: usize, context: &dyn std::fmt::Debug) {
    let (ca, cb) = (&a.screen().cursor, &b.screen().cursor);
    assert_eq!(
        (ca.x, ca.y, ca.pending_wrap, a.previous_char),
        (cb.x, cb.y, cb.pending_wrap, b.previous_char),
        "{context:x?}"
    );
    let (pa, pb) = (&a.screen().pages, &b.screen().pages);
    assert_eq!(pa.total_rows(), pb.total_rows(), "{context:x?}");
    for y in pa.total_rows().saturating_sub(count) as u32..pa.total_rows() as u32 {
        let (pin_a, pin_b) = (
            pa.pin(Point::screen(0, y)).unwrap(),
            pb.pin(Point::screen(0, y)).unwrap(),
        );
        // SAFETY: the pins are live and nothing changes either terminal here.
        unsafe {
            let (page_a, page_b) = (pin_a.page(), pin_b.page());
            let (row_a, row_b) = (*pin_a.row_and_cell().0, *pin_b.row_and_cell().0);
            let flags = |r: crate::page::Row| {
                (
                    (r.wrap(), r.wrap_continuation(), r.hyperlink(), r.grapheme()),
                    (
                        r.styled(),
                        r.dirty(),
                        r.blank(),
                        r.kitty_virtual_placeholder(),
                    ),
                )
            };
            assert_eq!(flags(row_a), flags(row_b), "row {y}: {context:x?}");

            let cells_a = &*pin_a.cells(crate::pagelist::CellSubset::All);
            let cells_b = &*pin_b.cells(crate::pagelist::CellSubset::All);
            for (x, (ca, cb)) in cells_a.iter().zip(cells_b).enumerate() {
                let bits = |cell: &Cell| {
                    let mut cell = *cell;
                    cell.set_style_id(0);
                    cell.cval()
                };
                assert_eq!(bits(ca), bits(cb), "{x},{y}: {context:x?}");
                assert_eq!(
                    style_of(page_a, ca),
                    style_of(page_b, cb),
                    "{x},{y}: {context:x?}"
                );
                assert_eq!(
                    (*page_a).lookup_grapheme(ca).map(|s| (*s).to_vec()),
                    (*page_b).lookup_grapheme(cb).map(|s| (*s).to_vec()),
                    "{x},{y}: {context:x?}"
                );
                assert_eq!(
                    link_of(page_a, ca),
                    link_of(page_b, cb),
                    "{x},{y}: {context:x?}"
                );
            }
        }
    }
}

/// Verify every page, whether or not the integrity feature is on.
fn verify_pages(t: &Terminal) {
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

/// Print `cps` after `setup` with `print` and with one `print_slice`, and
/// return the terminal that used `print_slice`.
#[track_caller]
fn check(opts: impl Fn() -> Options, setup: Setup, cps: &[u32]) -> Terminal {
    let mut scalar = Terminal::new(opts()).unwrap();
    let mut batched = Terminal::new(opts()).unwrap();
    setup(&mut scalar);
    setup(&mut batched);
    for &cp in cps {
        scalar.print(cp);
    }
    batched.print_slice(cps);
    assert_same(&scalar, &batched, &cps);
    batched
}

fn size(cols: CellCountInt, rows: CellCountInt) -> impl Fn() -> Options {
    move || Options {
        cols,
        rows,
        ..Options::default()
    }
}

fn codepoints(s: &str) -> Vec<u32> {
    s.chars().map(u32::from).collect()
}

/// Wide characters with a space after every second one.
fn mixed_width(len: u32) -> Vec<u32> {
    (0..len)
        .map(|i| if i % 3 == 2 { 0x20 } else { 0x4E00 + i % 512 })
        .collect()
}

fn letters(len: u32) -> Vec<u32> {
    (0..len).map(|i| 0x61 + i % 26).collect()
}

// Zig: "Terminal: printSliceAscii matches printSlice".
#[test]
fn print_slice_ascii_matches_print_slice() {
    // Printable ASCII including DEL, long enough to wrap and scroll.
    let bytes: Vec<u8> = (0..37u32).map(|i| 0x20 + (i * 7 % 0x60) as u8).collect();
    let cps: Vec<u32> = bytes.iter().map(|&b| b.into()).collect();
    let styled_row = |t: &mut Terminal| {
        // Another style, and a wide character that can't be replaced in bulk.
        t.set_attribute(Attribute::Bold);
        t.print_slice(&codepoints("abc\u{4E00}defgh"));
        t.set_attribute(Attribute::Unset);
        t.set_cursor_pos(1, 2);
    };
    let pending_wrap = |t: &mut Terminal| {
        t.print_slice(&codepoints("0123456789"));
        assert!(t.screen().cursor.pending_wrap);
    };
    let linked = |t: &mut Terminal| start_link(t, LINK, None);
    let drawing = |t: &mut Terminal| t.configure_charset(Slots::G0, Charset::DecSpecial);
    let setups: [Setup; 5] = [&|_| {}, &styled_row, &pending_wrap, &linked, &drawing];
    for setup in setups {
        let expected = check(size(10, 4), setup, &cps);
        let mut t = term(10, 4);
        setup(&mut t);
        t.print_slice_ascii(&bytes);
        assert_same(&expected, &t, &bytes);
    }
}

// Zig: "Terminal: printSlice charset batched fill".
#[test]
fn print_slice_charset_batched_fill() {
    let mut t = term(5, 2);
    t.configure_charset(Slots::G1, Charset::DecSpecial);
    t.invoke_charset(crate::charsets::ActiveSlot::Gl, Slots::G1, false);
    t.modes.set(Mode::GraphemeCluster, true);

    // Cells with only a background use the general path.
    t.set_attribute(Attribute::Bg8(crate::color::Name::Red));
    t.erase_display(EraseDisplay::Complete, false);

    for attr in [
        Attribute::Unset,
        Attribute::Unset,
        Attribute::Bold,
        Attribute::Bold,
        Attribute::Unset,
    ] {
        t.set_cursor_pos(1, 1);
        t.set_attribute(attr);
        let cps = codepoints("lqqqkmqqqj");
        // It must be one batch, both over blank cells and over other styles.
        assert_eq!(t.print_slice_fast::<false, u32>(&cps, true, false), 10);
        assert_eq!(t.plain_string(), "┌───┐\n└───┘");
        assert_eq!(t.previous_char, Some('j'.into()));
        assert!(t.screen().cursor.pending_wrap);
        for y in 0..2 {
            for x in 0..5 {
                let cell = at(&t, Point::active(x, y)).cell;
                assert_eq!(cell.style_id(), t.screen().cursor.style_id);
            }
        }
        verify_pages(&t);
    }
}

// Zig: "Terminal: printSlice charset matches scalar printing".
#[test]
fn print_slice_charset_matches_scalar_printing() {
    let bytes: Vec<u32> = (0x10..=0xFF).collect();
    let mixed = [
        0x100, 0x71, 0x301, 0x78, 0x4E00, 0x23, 0xFE0F, 0x1F600, 0x6A,
    ];
    for set in [Charset::DecSpecial, Charset::British] {
        for clusters in [false, true] {
            let setup = |t: &mut Terminal| {
                t.configure_charset(Slots::G0, set);
                t.modes.set(Mode::GraphemeCluster, clusters);
            };
            check(size(17, 4), &setup, &bytes);
            check(size(17, 4), &setup, &mixed);
            check(size(17, 4), &setup, &[&bytes[..], &mixed].concat());
        }
    }
}

// Zig: "Terminal: printSlice with hyperlink takes the fast path".
#[test]
fn print_slice_with_hyperlink_takes_the_fast_path() {
    let mut t = term(20, 3);
    start_link(&mut t, LINK, None);
    let cps = codepoints("abcdefghij");
    assert_eq!(t.print_slice_fast::<true, u32>(&cps, false, true), 10);

    // One map entry and one reference per cell, plus the cursor's.
    let page = cursor_page(&t);
    assert_eq!(page.hyperlink_count(), 10);
    // SAFETY: the cursor's page and link are live.
    let refs = unsafe { link_refs(t.screen().cursor_page(), t.screen().cursor.hyperlink_id) };
    assert_eq!(refs, 11);
    verify_pages(&t);
}

// Zig: "Terminal: printSlice with hyperlink matches print".
#[test]
fn print_slice_with_hyperlink_matches_print() {
    let inputs = [
        codepoints("hello world!abc"),
        codepoints("一二三四漢字あア"),
        codepoints("一 二12三 四a漢字 "),
    ];
    for styled in [false, true] {
        let setup = |t: &mut Terminal| {
            if styled {
                t.set_attribute(Attribute::Bold);
            }
            start_link(t, LINK, styled.then_some(b"id"));
        };
        for cps in &inputs {
            // In 7 columns wide characters reach the edge at an odd column, so
            // the spacer head is linked too.
            check(size(7, 3), &setup, cps);
            check(size(80, 3), &setup, cps);
        }
    }
}

// Zig: "Terminal: printSlice with hyperlink map full mid-run".
#[test]
fn print_slice_with_hyperlink_map_full_mid_run() {
    // The fast path writes what fits, print() grows the page, and the rest is
    // linked on the grown page.
    let wide: Vec<u32> = (0..50).map(|i| 0x4E00 + i).collect();
    for free in [0, 1, 2, 3, 7] {
        let setup = |t: &mut Terminal| {
            start_link(t, b"http://example.com/filler", None);
            while cursor_page(t).hyperlink_cells_free() > free {
                t.print('x'.into());
            }
            t.set_cursor_pos(1, 1);
            start_link(t, LINK, None);
        };
        for cps in [&letters(100), &wide, &mixed_width(80)] {
            check(size(30, 10), &setup, cps);
        }
    }
}

fn fill_first_page(t: &mut Terminal) {
    t.set_cursor_pos(t.rows.into(), 1);
    while cursor_page(t).size.rows != cursor_page(t).capacity.rows {
        t.linefeed();
    }
}

/// Run [`check`] and require that the slice moved the cursor to another page.
#[track_caller]
fn check_new_page(setup: Setup, cps: &[u32]) {
    let page_id = |t: &Terminal| {
        let node = t.screen().pages.pin(Point::active(0, 0)).unwrap().node;
        // SAFETY: the node is live.
        (node, unsafe { (*node).serial() })
    };
    for max_scrollback in [10_000, 10_000_000] {
        let opts = || Options {
            cols: 200,
            rows: 3,
            max_scrollback_bytes: Some(max_scrollback),
            ..Options::default()
        };
        let mut before = Terminal::new(opts()).unwrap();
        setup(&mut before);
        let old = page_id(&before);
        before.print_slice(cps);
        assert_ne!(old, page_id(&before));
        // Filling a page takes minutes in Miri, and the comparison fills two.
        if cfg!(miri) {
            return;
        }
        check(opts, setup, cps);
    }
}

// Zig: "Terminal: printSlice with hyperlink onto a new page mid-slice".
#[test]
fn print_slice_with_hyperlink_onto_a_new_page_mid_slice() {
    // The new page gives the cursor's link a new ID, which the rows after that
    // must use. Earlier links make the two IDs differ.
    let setup = |t: &mut Terminal| {
        for uri in [b"http://a", b"http://b", b"http://c"] {
            start_link(t, uri, None);
            t.print('x'.into());
        }
        fill_first_page(t);
    };
    check_new_page(&setup, &letters(200 * 5 + 7));
    check_new_page(&setup, &mixed_width(200 * 4 + 7));
}

// Zig: "Terminal: printSlice styled mixed width onto a new page mid-slice".
#[test]
fn print_slice_styled_mixed_width_onto_a_new_page_mid_slice() {
    let setup = |t: &mut Terminal| {
        for attr in [
            Attribute::Italic,
            Attribute::Faint,
            Attribute::Underline(crate::sgr::Underline::Single),
        ] {
            t.set_attribute(attr);
            t.print('y'.into());
            t.set_attribute(Attribute::Unset);
        }
        t.set_attribute(Attribute::Bold);
        fill_first_page(t);
    };
    check_new_page(&setup, &mixed_width(200 * 4 + 7));
}

// Zig: "Terminal: printSlice over linked cells matches print".
#[test]
fn print_slice_over_linked_cells_matches_print() {
    let linked = |t: &mut Terminal| {
        start_link(t, LINK, None);
        t.print_slice(&codepoints("oooooooooooo\u{4E00}"));
        t.set_cursor_pos(1, 3);
    };
    let other = |t: &mut Terminal| {
        linked(t);
        start_link(t, b"http://example.org", None);
    };
    let none = |t: &mut Terminal| {
        linked(t);
        t.screen_mut().end_hyperlink();
    };
    let setups: [Setup; 3] = [&linked, &other, &none];
    for setup in setups {
        check(size(15, 3), setup, &codepoints("abcdefghijklmnopq"));
        check(size(15, 3), setup, &codepoints("a二b三四 c漢defg"));
    }
}

/// Set up a cursor column, mode 2027 and optionally a right margin.
fn placed(clusters: bool, right: Option<usize>, col: usize) -> impl Fn(&mut Terminal) {
    move |t| {
        t.modes.set(Mode::GraphemeCluster, clusters);
        if let Some(right) = right {
            t.modes.set(Mode::EnableLeftAndRightMargin, true);
            t.set_left_and_right_margin(1, right);
        }
        t.set_cursor_pos(1, col);
    }
}

// Not a Zig test: a Zig codepoint has 21 bits, but ours are `u32`.
#[test]
fn print_slice_with_invalid_codepoints_matches_print() {
    let cps = [
        0x0100_0041,
        0x61,
        0x0020_0042,
        0x4E00,
        u32::MAX,
        0x4E8C,
        0x11_0000,
    ];
    for clusters in [false, true] {
        let setup = placed(clusters, None, 1);
        check(size(20, 2), &setup, &cps);
        for cp in cps {
            check(size(20, 2), &setup, &[cp, cp]);
        }
    }
}

// Zig: "Terminal: printSlice wide, space, wide at the right edge".
#[test]
fn print_slice_wide_space_wide_at_the_right_edge() {
    for right in [None, Some(5)] {
        for clusters in [false, true] {
            for col in 1..7 {
                let cps = codepoints("一 二 三");
                check(size(7, 3), &placed(clusters, right, col), &cps);
            }
        }
    }
}

// Zig: "Terminal: printSlice width transition at a pending wrap".
#[test]
fn print_slice_width_transition_at_a_pending_wrap() {
    for right in [None, Some(4)] {
        for clusters in [false, true] {
            let setup = placed(clusters, right, 1);
            check(size(4, 3), &setup, &codepoints("abcd一 二"));
            check(size(4, 3), &setup, &codepoints("一二a三"));
        }
    }

    let t = check(size(4, 2), &placed(true, None, 1), &codepoints("abcd一"));
    assert_eq!(t.plain_string(), "abcd\n一");
    assert_eq!(t.screen().cursor.x, 2);
}

// Zig: "Terminal: printSlice width transition without a grapheme break".
#[test]
fn print_slice_width_transition_without_a_grapheme_break() {
    for cps in [
        [0x61, 0x261D, 0x1F3FB, 0x62],
        [0x20, 0x4E00, 0x0903, 0x62],
        [0x61, 0x0600, 0x4E00, 0x62],
        [0x61, 0x1F1E6, 0x1F1E7, 0x62],
    ] {
        for clusters in [false, true] {
            for col in 1..4 {
                check(size(5, 3), &placed(clusters, None, col), &cps);
            }
        }
    }
}

// Zig: "Terminal: printSlice grapheme cluster inside a run".
#[test]
fn print_slice_grapheme_cluster_inside_a_run() {
    for cps in [
        &[0x4E00, 0x4E8C, 0x1F1E6, 0x1F1E7, 0x4E09][..],
        &[0x4E00, 0x1F44D, 0x1F3FB, 0x4E8C],
        &[0x61, 0x0430, 0x0431, 0x0903, 0x62],
    ] {
        for clusters in [false, true] {
            check(size(12, 3), &placed(clusters, None, 1), cps);
        }
    }
}

// Zig: "Terminal: printSlice run ending on a kitty placeholder".
#[test]
fn print_slice_run_ending_on_a_kitty_placeholder() {
    for cps in [
        &[0x4E00, 0x4E8C, PLACEHOLDER, 0x61][..],
        &[0x61, 0x62, PLACEHOLDER, 0x4E00],
        &[0x4E00, 0x20, PLACEHOLDER],
    ] {
        for clusters in [false, true] {
            check(size(6, 3), &placed(clusters, None, 1), cps);
        }
    }
}

/// ASCII, Latin-1, combining marks, wide characters and emoji, ZWJ and
/// variation selectors.
#[rustfmt::skip]
const ALPHABET: &[u32] = &[
    0x61, 0x62, 0x5A, 0x30, 0x20, 0x10, 0x1F, 0x7F, 0xE9, 0xFF, 0x301, 0x4E00, 0x4E01, 0x1F600,
    0x200D, 0xFE0F, 0x78, 0x79, 0x1F9D1, 0x0308, 0xAD, 0x3042, 0xAC00, 0x71, 0x72, 0x73, 0x74,
    0x75, 0x76, 0x77, 0x31, 0x32, 0x1F1E6, 0x1F1E7, 0x1100, 0x1161, 0x11A8, 0x200C, 0x0430, 0x03B1,
];

/// Mostly wide characters with narrow spaces, digits and punctuation, so that
/// the width changes every few codepoints, and some that cluster across a width
/// change: a skin tone after a narrow base, a spacing mark after a wide
/// character, and a prepend before one.
#[rustfmt::skip]
const CJK_ALPHABET: &[u32] = &[
    0x4E00, 0x4E8C, 0x4E09, 0x56DB, 0x6F22, 0x5B57, 0x3042, 0x30A2, 0xAC00, 0xFF21, 0x3001, 0x4E00,
    0x6587, 0x8A9E, 0x20, 0x20, 0x20, 0x20, 0x31, 0x32, 0x2E, 0x2C, 0x0430, 0x301, 0x1F1E6, 0x1F1E7,
    0xFE0F, 0x1F600, 0x261D, 0x1F3FB, 0x0903, 0x0600,
];

/// Apply the same random operations to two terminals, one that prints each
/// codepoint and one that prints slices cut at random. Port of
/// `testPrintSliceDifferential`.
fn differential(rng: &mut SplitMix64, alphabet: &[u32], ops: usize, cols: u16, rows: u16) {
    let mut scalar = term(cols, rows);
    let mut batched = term(cols, rows);
    let mut cps = Vec::new();
    let max_col = usize::from(cols);
    // Miri is thousands of times slower.
    let ops = if cfg!(miri) { ops / 25 } else { ops };
    for step in 0..ops {
        let op = rng.range_inclusive(0, 21);
        if op <= 9 {
            let n = rng.range_inclusive(1, 64);
            cps = (0..n)
                .map(|_| alphabet[rng.range_inclusive(0, alphabet.len() - 1)])
                .collect();
            for &cp in &cps {
                scalar.print(cp);
            }
            let mut rest = &cps[..];
            while !rest.is_empty() {
                let (chunk, tail) = rest.split_at(rng.range_inclusive(1, rest.len()));
                batched.print_slice(chunk);
                rest = tail;
            }
        } else {
            let on = rng.bool();
            let row = rng.range_inclusive(1, rows.into());
            let mut col = rng.range_inclusive(1, max_col);
            let mut margins = (0, 0);
            if op == 16 {
                let left = rng.range_inclusive(1, max_col / 2);
                // Sometimes two columns, which one wide character fills.
                let right = if on {
                    left + 1
                } else {
                    rng.range_inclusive(max_col / 2, max_col)
                };
                margins = (left, right);
            }
            if op == 21 {
                // Outside the margins, from where text runs to the screen edge
                // or the right margin.
                let left = usize::from(scalar.scrolling_region.left) + 1;
                let right = usize::from(scalar.scrolling_region.right) + 1;
                if right < max_col && (left == 1 || on) {
                    col = rng.range_inclusive(right + 1, max_col);
                } else if left > 1 {
                    col = rng.range_inclusive(1, left - 1);
                }
            }
            let rgb = crate::color::Rgb::new(rng.byte(), rng.byte(), rng.byte());
            let pick = rng.range_inclusive(0, 3);
            for t in [&mut scalar, &mut batched] {
                match op {
                    10 => {
                        t.carriage_return();
                        t.linefeed();
                    }
                    11 | 21 => t.set_cursor_pos(row, col),
                    12 => t.set_attribute(match pick {
                        0 => Attribute::Unset,
                        1 => Attribute::Bold,
                        2 => Attribute::DirectColorFg(rgb),
                        _ => Attribute::Fg8(crate::color::Name::Red),
                    }),
                    13 => t.modes.set(Mode::Insert, on),
                    14 => t.modes.set(Mode::Wraparound, on),
                    15 => t.modes.set(Mode::GraphemeCluster, on),
                    16 => {
                        t.modes.set(Mode::EnableLeftAndRightMargin, true);
                        t.set_left_and_right_margin(margins.0, margins.1);
                    }
                    17 => t.set_left_and_right_margin(0, 0),
                    18 => {
                        let uri: &[u8] = [
                            LINK,
                            b"http://example.com/a",
                            b"http://example.org/a/much/longer/path?with=a&query",
                        ][pick % 3];
                        start_link(t, uri, on.then_some(b"x"));
                    }
                    19 => t.screen_mut().end_hyperlink(),
                    20 => {
                        let set = [
                            Charset::Utf8,
                            Charset::Ascii,
                            Charset::British,
                            Charset::DecSpecial,
                        ][pick];
                        t.configure_charset(Slots::G0, set);
                    }
                    _ => unreachable!(),
                }
            }
        }
        // 64 codepoints touch at most 128 rows and the active area. The rows
        // above no longer change, so check everything only now and then.
        let context = (op, &cps);
        assert_same_rows(&scalar, &batched, usize::from(rows) + 128, &context);
        if step % 25 == 0 {
            assert_same(&scalar, &batched, &context);
        }
    }
    assert_same(&scalar, &batched, &"the end");
}

// Zig: "Terminal: printSlice differential fuzz vs print". The random numbers are
// not Zig's: the two terminals only have to agree with each other.
#[test]
fn print_slice_differential_fuzz_vs_print() {
    let mut rng = SplitMix64::new(0xC0FFEE);
    differential(&mut rng, ALPHABET, 500, 80, 24);
    differential(&mut rng, ALPHABET, 500, 10, 4);
    differential(&mut rng, ALPHABET, 500, 5, 2);
    differential(&mut rng, ALPHABET, 200, 2, 2);
}

// Zig: "Terminal: printSlice differential fuzz vs print, CJK with spaces".
#[test]
fn print_slice_differential_fuzz_vs_print_cjk_with_spaces() {
    let mut rng = SplitMix64::new(0xC1C1);
    differential(&mut rng, CJK_ALPHABET, 250, 80, 24);
    differential(&mut rng, CJK_ALPHABET, 250, 11, 4);
    differential(&mut rng, CJK_ALPHABET, 250, 5, 2);
    differential(&mut rng, CJK_ALPHABET, 200, 3, 2);
}
