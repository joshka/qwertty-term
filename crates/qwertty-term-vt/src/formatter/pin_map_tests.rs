//! Ports of upstream's `PageList ...` formatter tests and the ones that check
//! which pin each byte of output came from.

use super::tests::{feed, feed_more, select};
use super::*;

fn first(t: &Terminal) -> *mut Node {
    t.screen().pages.get_top_left(Tag::Screen).node
}

fn last(t: &Terminal) -> *mut Node {
    t.screen().pages.get_bottom_right(Tag::Screen).unwrap().node
}

/// Format cells of the active screen's page list, defaulting to all of it.
fn format_list(t: &Terminal, opts: &Options, tl: Option<Pin>, br: Option<Pin>) -> Output {
    let pages = &t.screen().pages;
    let mut out = Output::with_pin_map();
    let tl = tl.unwrap_or_else(|| pages.get_top_left(Tag::Screen));
    let br = br.unwrap_or_else(|| pages.get_bottom_right(Tag::Screen).unwrap());
    format_page_list(pages, opts, tl, br, false, &mut out);
    assert_eq!(out.bytes.len(), out.pin_map().unwrap().len());
    out
}

fn format_terminal(t: &Terminal, opts: &Options, extra: TerminalExtra, content: Content) -> Output {
    let mut out = Output::with_pin_map();
    let mut formatter = TerminalFormatter::new(t, opts);
    formatter.extra = extra;
    formatter.content = content;
    formatter.format(&mut out);
    assert_eq!(out.bytes.len(), out.pin_map().unwrap().len());
    out
}

/// `(on the first page, x)` for every byte after the leading newlines, and the
/// text of those bytes.
fn trimmed(t: &Terminal, out: &Output) -> (String, Vec<(bool, u16)>) {
    let start = out
        .bytes
        .iter()
        .position(|b| !matches!(b, b'\r' | b'\n'))
        .unwrap();
    let map = out.pin_map().unwrap();
    for i in 0..start {
        assert_eq!(map.get(i).unwrap().node, first(t));
    }
    let pins = (start..map.len())
        .map(|i| map.get(i).unwrap())
        .map(|pin| (pin.node == first(t), pin.x))
        .collect();
    (
        String::from_utf8(out.bytes[start..].to_vec()).unwrap(),
        pins,
    )
}

/// `(x, y)` of every byte.
fn coords(out: &Output) -> Vec<(u16, u16)> {
    let map = out.pin_map().unwrap();
    (0..map.len())
        .map(|i| map.get(i).unwrap())
        .map(|pin| (pin.x, pin.y))
        .collect()
}

/// `(x, y)` for `xs` on row `y`.
fn on_row(xs: std::ops::Range<u16>, y: u16) -> Vec<(u16, u16)> {
    xs.map(|x| (x, y)).collect()
}

/// A terminal with the cursor on the last row of its first page.
fn at_end_of_first_page(cols: u16, rows: u16) -> (Terminal, u16) {
    let t = feed(cols, rows, b"");
    // SAFETY: the page is live while the terminal is.
    let page_rows = unsafe { (*first(&t)).data.capacity.rows };
    let t = feed_more(t, "\r\n".repeat(page_rows as usize - 1).as_bytes());
    assert_eq!(first(&t), last(&t));
    (t, page_rows)
}

// "Page plain single wide char soft-wrapped unwrapped"
#[test]
fn page_wide_char_soft_wrapped_unwrapped() {
    let t = feed(3, 24, "1A⚡".as_bytes());
    let opts = Options {
        unwrap: true,
        ..Options::plain()
    };
    // SAFETY: the page is live while the terminal is.
    let page = unsafe { &(*first(&t)).data };
    for (start, expected) in [((0, 0), "1A⚡"), ((2, 0), "⚡"), ((1, 1), "⚡")] {
        let mut out = Output::with_pin_map();
        let mut formatter = PageFormatter::new(page, &opts);
        (formatter.start_x, formatter.start_y) = start;
        let state = formatter.format(&mut out);
        assert_eq!(out.bytes(), expected.as_bytes());
        assert_eq!((state.rows, state.cells), (23, 1));
        let points = &out.pin_map().unwrap().points;
        assert_eq!(points.len(), expected.len());
        for point in &points[expected.len() - "⚡".len()..] {
            assert_eq!(*point, Coordinate::new(0, 1));
        }
    }
}

// "PageList plain single line", "Screen plain single line",
// "TerminalFormatter plain with pin_map"
#[test]
fn plain_single_line() {
    let t = feed(80, 24, b"hello, world");
    let list = format_list(&t, &Options::plain(), None, None);
    let opts = Options::plain();
    let terminal = format_terminal(&t, &opts, TerminalExtra::styles(), Content::All);
    for out in [list, terminal] {
        assert_eq!(out.bytes(), b"hello, world");
        assert_eq!(coords(&out), on_row(0..12, 0));
        assert_eq!(out.pin_map().unwrap().get(0).unwrap().node, first(&t));
        assert!(out.pin_map().unwrap().get(12).is_none());
    }
}

// "Screen plain multiline", "TerminalFormatter plain multiline with pin_map"
#[test]
fn plain_multiline() {
    let t = feed(80, 24, b"hello\r\nworld");
    let out = format_terminal(&t, &Options::plain(), TerminalExtra::none(), Content::All);
    assert_eq!(out.bytes(), b"hello\nworld");
    let expected = [on_row(0..5, 0), vec![(4, 0)], on_row(0..5, 1)].concat();
    assert_eq!(coords(&out), expected);
}

// "Screen plain with selection", "TerminalFormatter with selection and pin_map"
#[test]
fn plain_selection() {
    let t = feed(80, 24, b"line1\r\nline2\r\nline3");
    let content = select(&t, (0, 1), (4, 1), false);
    let out = format_terminal(&t, &Options::plain(), TerminalExtra::none(), content);
    assert_eq!(out.bytes(), b"line2");
    assert_eq!(coords(&out), on_row(0..5, 1));
}

// "PageList plain spanning two pages"
#[test]
fn plain_two_pages() {
    let (t, _) = at_end_of_first_page(80, 24);
    let t = feed_more(t, b"page one\r\npage two");
    assert_ne!(first(&t), last(&t));
    let (text, pins) = trimmed(&t, &format_list(&t, &Options::plain(), None, None));
    assert_eq!(text, "page one\npage two");
    let one = (0..8).map(|x| (true, x));
    let two = (0..8).map(|x| (false, x));
    let expected: Vec<_> = one.chain([(false, 0)]).chain(two).collect();
    assert_eq!(pins, expected);
}

// "PageList soft-wrapped line spanning two pages without unwrap" and
// "... with unwrap"
#[test]
fn plain_soft_wrap_across_pages() {
    let (t, _) = at_end_of_first_page(10, 3);
    let t = feed_more(t, b"hello world test");
    assert_ne!(first(&t), last(&t));
    for (unwrap, expected) in [(false, "hello worl\nd test"), (true, "hello world test")] {
        let opts = Options {
            unwrap,
            ..Options::plain()
        };
        let (text, pins) = trimmed(&t, &format_list(&t, &opts, None, None));
        assert_eq!(text, expected);
        assert!(pins[..10].iter().all(|&(on_first, _)| on_first));
        assert!(pins[10..].iter().all(|&(on_first, _)| !on_first));
    }
}

// "PageList selection ending on spacer head"
#[test]
fn selection_ending_on_spacer_head() {
    for across_pages in [false, true] {
        let (t, y) = if across_pages {
            let (t, rows) = at_end_of_first_page(3, 3);
            (t, rows - 1)
        } else {
            (feed(3, 3, b""), 0)
        };
        let t = feed_more(t, "1A⚡Z".as_bytes());
        let start = Pin::with(first(&t), y, 0);
        let end = Pin::with(first(&t), y, 2);
        // SAFETY: the page list is live while the terminal is.
        let mut glyph = unsafe { end.down(1) }.unwrap();
        glyph.x = 0;
        assert_eq!(across_pages, glyph.node != first(&t));

        let unwrap = Options {
            unwrap: true,
            ..Options::plain()
        };
        for (tl, expected) in [(end, "⚡"), (start, "1A⚡")] {
            let out = format_list(&t, &unwrap, Some(tl), Some(end));
            assert_eq!(out.bytes(), expected.as_bytes());
            for i in expected.len() - "⚡".len()..expected.len() {
                assert!(out.pin_map().unwrap().get(i).unwrap().eql(glyph));
            }
        }
        for (opts, rectangle) in [(&Options::plain(), false), (&unwrap, true)] {
            let mut out = Output::new();
            format_page_list(&t.screen().pages, opts, start, end, rectangle, &mut out);
            assert_eq!(out.bytes(), b"1A");
        }
    }
}

// "PageList VT spanning two pages"
#[test]
fn vt_two_pages() {
    let (t, _) = at_end_of_first_page(80, 24);
    let t = feed_more(t, b"\x1b[1mpage one\r\npage two");
    let (text, pins) = trimmed(&t, &format_list(&t, &Options::vt(), None, None));
    assert_eq!(
        text,
        "\x1b[0m\x1b[1mpage one\x1b[0m\r\n\x1b[0m\x1b[1mpage two\x1b[0m"
    );
    assert!(pins.iter().any(|&(on_first, _)| on_first));
    assert!(pins.iter().any(|&(on_first, _)| !on_first));
}

// "PageList plain with x offset on single page", "... with start_x only" and
// "... with end_x only"
#[test]
fn plain_x_offsets() {
    let opts = Options::plain();
    let t = feed(80, 24, b"hello world\r\ntest case\r\nfoo bar");
    let pin = |x, y| Some(Pin::with(first(&t), y, x));

    let out = format_list(&t, &opts, pin(6, 0), pin(2, 2));
    assert_eq!(out.bytes(), b"world\ntest case\nfoo");
    assert_eq!(coords(&out)[..5], on_row(6..11, 0));

    let out = format_list(&t, &opts, pin(6, 0), None);
    assert_eq!(out.bytes(), b"world\ntest case\nfoo bar");
    assert_eq!(coords(&out)[..5], on_row(6..11, 0));

    let out = format_list(&t, &opts, None, pin(2, 1));
    assert_eq!(out.bytes(), b"hello world\ntes");
    let expected = [on_row(0..11, 0), vec![(10, 0)], on_row(0..3, 1)].concat();
    assert_eq!(coords(&out), expected);
}

// "PageList plain with x offset spanning two pages"
#[test]
fn plain_x_offset_two_pages() {
    let (t, page_rows) = at_end_of_first_page(80, 24);
    let t = feed_more(t, b"hello world\r\nfoo bar test");
    let tl = Pin::with(first(&t), page_rows - 1, 6);
    let br = Pin::with(last(&t), 0, 2);
    let (text, pins) = trimmed(&t, &format_list(&t, &Options::plain(), Some(tl), Some(br)));
    assert_eq!(text, "world\nfoo");
    let one = (6..11).map(|x| (true, x));
    let expected: Vec<_> = one
        .chain([(false, 0)])
        .chain((0..3).map(|x| (false, x)))
        .collect();
    assert_eq!(pins, expected);
}

// "PageList VT without trim keeps trailing blank rows"
#[test]
fn vt_without_trim_keeps_trailing_blank_rows() {
    let t = feed(10, 6, b"one\r\ntwo");
    let no_trim = |opts| Options {
        trim: false,
        ..opts
    };
    let out = format_list(&t, &no_trim(Options::vt()), None, None);
    assert_eq!(out.bytes(), b"one\r\ntwo\r\n\r\n\r\n\r\n");
    let newlines = [
        (2, 1),
        (2, 1),
        (0, 2),
        (0, 2),
        (0, 3),
        (0, 3),
        (0, 4),
        (0, 4),
    ];
    assert_eq!(coords(&out)["one\r\ntwo".len()..], newlines);

    let out = format_list(&t, &Options::vt(), None, None);
    assert_eq!(out.bytes(), b"one\r\ntwo");
    let out = format_list(&t, &no_trim(Options::plain()), None, None);
    assert_eq!(out.bytes(), b"one\ntwo");

    // "PageList VT without trim keeps a blank screen"
    let out = format_list(&feed(10, 4, b""), &no_trim(Options::vt()), None, None);
    assert_eq!(out.bytes(), b"\r\n\r\n\r\n");
}

// "PageList VT without trim keeps trailing blank rows across pages"
#[test]
fn vt_without_trim_keeps_trailing_blank_rows_across_pages() {
    let (t, page_rows) = at_end_of_first_page(10, 3);
    let t = feed_more(t, b"x\r\n\r\n");
    assert_ne!(first(&t), last(&t));
    let opts = Options {
        trim: false,
        ..Options::vt()
    };
    let out = format_list(&t, &opts, None, None);
    assert!(out.bytes().ends_with(b"x\r\n\r\n"));
    let pin = |from_end| {
        let map = out.pin_map().unwrap();
        map.get(map.len() - from_end).unwrap()
    };
    assert_eq!((pin(4).node, pin(4).y), (first(&t), page_rows - 1));
    assert_eq!((pin(2).node, pin(2).x), (last(&t), 0));
}

// "TerminalFormatter vt with palette and pin_map" and the pin-map half of the
// "Screen vt with ..." and "Terminal vt with ..." tests: state without a cell
// maps to a nearby one.
#[test]
fn extras_are_mapped() {
    let t = feed(
        80,
        24,
        b"\x1b]4;0;rgb:12/34/56\x1b\\\x1b[?2004h\x1b(0\x1b[=3;1u\x1b[1\"q\x1b]7;file:///a\x1b\\\
          \x1b]8;;http://example.com\x1b\\\x1b[1mhello",
    );
    for extra in [TerminalExtra::styles(), TerminalExtra::all()] {
        let out = format_terminal(&t, &Options::vt(), extra, Content::All);
        let map = out.pin_map().unwrap();
        assert!((0..map.len()).all(|i| map.get(i).unwrap().node == first(&t)));
        assert_eq!(coords(&out)[0], (0, 0));
        assert_eq!(*coords(&out).last().unwrap(), (4, 0));
    }
}

// "Page VT switches between hyperlinks without closing"
#[test]
fn vt_hyperlink_points() {
    let (a, b) = (
        "\x1b]8;;https://a.example\x1b\\",
        "\x1b]8;;https://b.example\x1b\\",
    );
    let close = "\x1b]8;;\x1b\\";
    let input = format!("{a}ab{b}cd{close}");
    let t = feed(80, 24, input.as_bytes());
    let out = format_list(&t, &Options::vt(), None, None);
    assert_eq!(out.bytes(), input.as_bytes());
    let expected = [
        vec![(0, 0); a.len() + 1],
        vec![(1, 0)],
        vec![(2, 0); b.len() + 1],
        vec![(3, 0); 1 + close.len()],
    ];
    assert_eq!(coords(&out), expected.concat());
}

// "Page VT steps over a gap"
#[test]
fn vt_gap_points() {
    let t = feed(20, 5, b"\x1b[41mred\x1b[0m\x1b[10Gplain");
    let out = format_list(&t, &Options::vt(), None, None);
    let text = std::str::from_utf8(out.bytes()).unwrap();
    assert_eq!(text, "\x1b[0m\x1b[48;5;1mred\x1b[6C\x1b[0mplain");
    let step = text.find("\x1b[6C").unwrap();
    assert_eq!(coords(&out)[step..step + 4], [(3, 0); 4]);
}
