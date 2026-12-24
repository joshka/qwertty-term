//! Ports of upstream's tests for VT output that rebuilds a terminal: hyperlinks,
//! blank and background-only cells, and the cursor.

use super::tests::{feed, feed_more, fmt};
use super::*;
use crate::page::hyperlink::LinkKey;
use crate::point::Point;

/// Feed a terminal's formatted state to a new one of the same size.
fn replay(t: &Terminal, opts: &Options, extra: TerminalExtra) -> Terminal {
    feed(t.cols, t.rows, format_bytes(t, opts, extra).as_slice())
}

fn format_bytes(t: &Terminal, opts: &Options, extra: TerminalExtra) -> Vec<u8> {
    let mut out = Output::new();
    let mut formatter = TerminalFormatter::new(t, opts);
    formatter.extra = extra;
    formatter.format(&mut out);
    out.into_bytes()
}

fn cursor_only() -> TerminalExtra {
    TerminalExtra {
        screen: ScreenExtra {
            cursor: true,
            ..ScreenExtra::none()
        },
        ..TerminalExtra::none()
    }
}

/// The position, pending wrap and origin mode of the cursor.
fn cursor(t: &Terminal) -> (u16, u16, bool, bool) {
    let cursor = &t.screen().cursor;
    let origin = t.modes.get(Mode::Origin);
    (cursor.x, cursor.y, cursor.pending_wrap, origin)
}

/// Everything about a cell that a replay should restore.
#[derive(Debug, PartialEq)]
struct CellState {
    tag: ContentTag,
    wide: Wide,
    /// The codepoint or background color.
    content: (u32, Option<(u8, u8, u8)>),
    style: Style,
    link: Option<(Option<Vec<u8>>, Vec<u8>)>,
}

fn cell_states(t: &Terminal) -> Vec<CellState> {
    let positions = (0..t.rows).flat_map(|y| (0..t.cols).map(move |x| (x, y)));
    positions
        .map(|(x, y)| {
            let pages = &t.screen().pages;
            let pin = pages.pin(Point::active(x, u32::from(y))).unwrap();
            // SAFETY: the pin is in a live page, and so are its cell and style.
            unsafe {
                let page = pages.node_data(pin.node);
                let cell = &*pin.row_and_cell().1;
                CellState {
                    tag: cell.content_tag(),
                    wide: cell.wide(),
                    content: match cell.content_tag() {
                        ContentTag::BgColorPalette => (cell.color_palette().into(), None),
                        ContentTag::BgColorRgb => (0, Some(cell.color_rgb())),
                        _ => (cell.codepoint(), None),
                    },
                    style: if cell.has_styling() {
                        *page.style_by_id(cell.style_id())
                    } else {
                        Style::default()
                    },
                    link: page.hyperlink_key(cell).map(|key| match key {
                        LinkKey::Implicit(_, uri) => (None, uri),
                        LinkKey::Explicit(id, uri) => (Some(id), uri),
                    }),
                }
            }
        })
        .collect()
}

// The `Page VT ...` hyperlink tests, where the output is the input.
#[test]
fn hyperlinks_roundtrip_verbatim() {
    for input in [
        // "Page VT with hyperlinks"
        "\x1b]8;;https://example.com\x1b\\link text\x1b]8;;\x1b\\ normal",
        // "Page VT with explicit hyperlink id"
        "\x1b]8;id=a;https://example.com\x1b\\one\x1b]8;;\x1b\\",
        // "Page VT with hyperlink across rows"
        "\x1b]8;;https://example.com\x1b\\ab\r\ncd\x1b]8;;\x1b\\",
    ] {
        assert_eq!(fmt(&feed(80, 24, input.as_bytes()), &Options::vt()), input);
    }
}

// "Page VT steps over blank cells in a hyperlink"
#[test]
fn hyperlink_steps_over_blanks() {
    let t = feed(
        80,
        24,
        b"\x1b]8;;https://example.com\x1b\\ab\x1b[5Gcd\x1b]8;;\x1b\\",
    );
    assert_eq!(
        fmt(&t, &Options::vt()),
        "\x1b]8;;https://example.com\x1b\\ab\x1b[2Ccd\x1b]8;;\x1b\\"
    );
}

// "Page VT unwrap closes a hyperlink before blank cells"
#[test]
fn unwrap_closes_hyperlink_before_blanks() {
    let t = feed(
        10,
        5,
        "\x1b]8;;https://example.com\x1b\\abc\x1b[10G中\x1b]8;;\x1b\\".as_bytes(),
    );
    let opts = Options {
        unwrap: true,
        ..Options::vt()
    };
    assert_eq!(
        fmt(&t, &opts),
        "\x1b]8;;https://example.com\x1b\\abc\x1b]8;;\x1b\\      \
         \x1b]8;;https://example.com\x1b\\中\x1b]8;;\x1b\\"
    );
}

// "Page VT closes a hyperlink on a row without hyperlinks"
#[test]
fn hyperlink_closed_on_later_row() {
    let t = feed(
        80,
        24,
        b"\x1b]8;;https://example.com\x1b\\ab\x1b]8;;\x1b\\\r\ncd",
    );
    assert_eq!(
        fmt(&t, &Options::vt()),
        "\x1b]8;;https://example.com\x1b\\ab\r\n\x1b]8;;\x1b\\cd"
    );
}

// "Terminal vt restores hyperlinks of cells"
#[test]
fn replay_restores_hyperlinks() {
    let t = feed(
        20,
        3,
        b"\x1b]8;;https://a.example\x1b\\aa\x1b]8;;\x1b\\ \
          \x1b]8;id=x;https://b.example\x1b\\bb\x1b[5Gbb\x1b]8;;\x1b\\\r\n\
          \x1b]8;;https://a.example\x1b\\\x1b[1mcc\x1b[0m\x1b]8;;\x1b\\ plain",
    );
    let replayed = replay(&t, &Options::vt(), TerminalExtra::styles());
    assert_eq!(cell_states(&t), cell_states(&replayed));
}

// "Screen vt with hyperlink"
#[test]
fn replay_restores_open_hyperlink() {
    let t = feed(80, 24, b"\x1b]8;;http://example.com\x1b\\hello");
    let replayed = replay(&t, &Options::vt(), TerminalExtra::styles());
    let uri = |t: &Terminal| t.screen().cursor.hyperlink.as_ref().unwrap().uri.clone();
    assert_eq!(uri(&t), b"http://example.com");
    assert_eq!(uri(&t), uri(&replayed));
}

// "Screen vt with kitty keyboard"
#[test]
fn replay_restores_kitty_keyboard() {
    let t = feed(80, 24, b"\x1b[=3;1uhello");
    let replayed = replay(&t, &Options::vt(), TerminalExtra::all());
    let flags = |t: &Terminal| t.screen().kitty_keyboard.current().int();
    assert_eq!(flags(&t), 3);
    assert_eq!(flags(&t), flags(&replayed));
}

// "Page VT erases cells that only have a background"
#[test]
fn background_cells_are_erased() {
    let t = feed(10, 5, b"CPU:\x1b[41m\x1b[K\x1b[0m");
    assert_eq!(
        fmt(&t, &Options::vt()),
        "CPU:\x1b[0m\x1b[48;5;1m\x1b[6X\x1b[6C\x1b[0m"
    );
}

// "Page VT keeps rows that only have a background"
#[test]
fn background_rows_are_kept() {
    let t = feed(5, 2, b"\x1b[44m\x1b[2J\x1b[Hab\x1b[0m");
    assert_eq!(
        fmt(&t, &Options::vt()),
        "\x1b[0m\x1b[48;5;4mab\x1b[3X\x1b[3C\x1b[0m\r\n\
         \x1b[0m\x1b[48;5;4m\x1b[5X\x1b[5C\x1b[0m"
    );
}

// "Page VT unwrap writes blanks before a wrapped wide character"
#[test]
fn unwrap_writes_blanks_without_style() {
    let t = feed(10, 5, "\x1b[41mabc\x1b[0m\x1b[10G中".as_bytes());
    let opts = Options {
        unwrap: true,
        ..Options::vt()
    };
    assert_eq!(fmt(&t, &opts), "\x1b[0m\x1b[48;5;1mabc\x1b[0m      中");
}

// "Terminal vt restores gaps and cells that only have a background"
#[test]
fn replay_restores_gaps_and_backgrounds() {
    let t = feed(
        20,
        4,
        b"\x1b[41mred\x1b[0m\x1b[10Gplain\r\n\
          \x1b[44m\x1b[K\x1b[0m\r\n\
          CPU:\x1b[42m\x1b[K\x1b[48;2;1;2;3m\x1b[15G\x1b[3X\x1b[0m\x1b[19Gx\r\n  \
          spaces  \x1b[1mbold\x1b[0m",
    );
    let replayed = replay(&t, &Options::vt(), TerminalExtra::styles());
    assert_eq!(cell_states(&t), cell_states(&replayed));
}

// "Terminal vt cursor preserves pending wrap", "... over a blank cell" and
// "... after a wide character"
#[test]
fn replay_restores_pending_wrap() {
    for input in ["abcd", "abcd\x1b7\x1b[2K\x1b8", "ab\u{1F600}"] {
        let t = feed(4, 2, input.as_bytes());
        assert!(t.screen().cursor.pending_wrap, "{input:?}");
        let replayed = replay(&t, &Options::vt(), cursor_only());
        assert_eq!(cursor(&t), cursor(&replayed), "{input:?}");
        assert_eq!(cell_states(&t), cell_states(&replayed), "{input:?}");

        let (t, replayed) = (feed_more(t, b"X"), feed_more(replayed, b"X"));
        assert_eq!(cell_states(&t), cell_states(&replayed), "{input:?}");
    }
}

// "Terminal vt cursor preserves pending wrap at the right margin"
#[test]
fn replay_restores_pending_wrap_at_margin() {
    for input in [
        "\x1b[?69h\x1b[;2s00",
        "\x1b[?69h\x1b[3;6s\x1b[1;5H\u{1F600}",
        "\x1b[?69h\x1b[3;6s\x1b[1;20Hx",
    ] {
        let t = feed(20, 4, input.as_bytes());
        assert!(t.screen().cursor.pending_wrap, "{input:?}");
        let replayed = replay(&t, &Options::vt(), TerminalExtra::all());
        assert_eq!(cursor(&t), cursor(&replayed), "{input:?}");

        let (t, replayed) = (feed_more(t, b"X"), feed_more(replayed, b"X"));
        assert_eq!(cell_states(&t), cell_states(&replayed), "{input:?}");
    }
}

// "Terminal vt without trim keeps blank rows at the bottom"
#[test]
fn replay_without_trim_keeps_blank_rows() {
    let t = feed(
        10,
        5,
        b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\x1b[3;1H\x1b[J",
    );
    let opts = Options {
        trim: false,
        ..Options::vt()
    };
    let replayed = replay(&t, &opts, cursor_only());
    assert_eq!(cell_states(&t), cell_states(&replayed));
    assert_eq!(cursor(&t), cursor(&replayed));
}

// "Terminal vt with cursor in origin mode"
#[test]
fn replay_restores_cursor_in_origin_mode() {
    for input in [
        "\x1b[3;8r\x1b[?6h\x1b[2;5H",
        "\x1b[?69h\x1b[3;8r\x1b[4;15s\x1b[?6h\x1b[2;3H",
        "\x1b[3;8r\x1b[?6h\x1b[2;20Hx",
    ] {
        let t = feed(20, 10, input.as_bytes());
        let replayed = replay(&t, &Options::vt(), TerminalExtra::all());
        assert!(t.modes.get(Mode::Origin));
        assert_eq!(cursor(&t), cursor(&replayed), "{input:?}");
    }
}

// "Terminal vt with cursor in origin mode without the region"
#[test]
fn origin_mode_without_region_is_absolute() {
    let t = feed(20, 10, b"\x1b[3;8r\x1b[?6h\x1b[2;5H");
    let extra = TerminalExtra {
        scrolling_region: false,
        ..TerminalExtra::all()
    };
    let out = t.format(&Options::vt(), &extra);
    assert!(out.contains("\x1b[4;5H"), "{out:?}");
}

// "Terminal vt with tabstops"
#[test]
fn replay_restores_tabstops_and_content() {
    let t = feed(
        80,
        24,
        b"\x1b[3g\x1b[5G\x1bH\x1b[15G\x1bH\x1b[30G\x1bH\x1b[Hhello",
    );
    let extra = TerminalExtra {
        tabstops: true,
        ..cursor_only()
    };
    let replayed = replay(&t, &Options::vt(), extra);
    let stops: Vec<_> = (0..80).filter(|&col| replayed.tabstops.get(col)).collect();
    assert_eq!(stops, [4, 14, 29]);
    assert_eq!(cell_states(&t), cell_states(&replayed));
    assert_eq!(cursor(&t), cursor(&replayed));
}

// "Page html trailing blank lines"
#[test]
fn html_trailing_blank_lines() {
    let t = feed(80, 24, b"hello\r\nworld\r\n\r\n");
    let pages = &t.screen().pages;
    // SAFETY: the page is live while the terminal is.
    let page = unsafe { pages.node_data(pages.get_top_left(Tag::Screen).node) };
    let mut out = Output::new();
    let state = PageFormatter::new(page, &Options::html()).format(&mut out);
    assert_eq!(state.rows, 22);
    assert_eq!(
        out.into_string(),
        "<div style=\"font-family: monospace; white-space: pre;\">hello\nworld</div>"
    );
}

/// The HTML of a hyperlink with the text "link".
fn html_link(uri: &[u8]) -> String {
    let input = [b"\x1b]8;;", uri, b"\x1b\\link\x1b]8;;\x1b\\ normal"].concat();
    let html = fmt(&feed(80, 24, &input), &Options::html());
    html.strip_prefix("<div style=\"font-family: monospace; white-space: pre;\">")
        .and_then(|html| html.strip_suffix("link</a> normal</div>"))
        .unwrap_or_else(|| panic!("{html:?}"))
        .to_owned()
}

// "Page HTML hyperlink href is only written for allowed URIs"
#[test]
fn html_href_allowlist() {
    for uri in [
        "http://example.com",
        "https://example.com",
        "HTTPS://example.com",
        "mailto:a@example.com",
        "file:///home/user/a.txt",
        "file://localhost/home/user/a.txt",
        "file://myhost/home/user/a.txt",
        "FILE:///C:/Users/a.txt",
    ] {
        assert_eq!(html_link(uri.as_bytes()), format!("<a href=\"{uri}\">"));
    }
    for uri in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html,<script>alert(1)</script>",
        "blob:https://example.com/1",
        " javascript:alert(1)",
        " https://example.com",
        "ssh://example.com",
        "x-custom://example.com",
        "//example.com/a",
        "/etc/passwd",
        "example.com",
        "https:example.com",
        "file:/home/user/a.txt",
        "file:home/user/a.txt",
        "http",
    ] {
        assert_eq!(html_link(uri.as_bytes()), "<a href=\"#\">", "{uri}");
    }
}

// "Page HTML hyperlink href percent-encodes bytes outside printable ASCII". This
// calls the encoder because the OSC parser replaces invalid UTF-8 in URIs.
#[test]
fn html_href_percent_encoding() {
    let mut out = Vec::new();
    write_link_html(
        &mut out,
        b"https://example.com/caf\xC3\xA9 a\xFF\x7F?a=\"1\"&b=<2>",
    );
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "<a href=\"https://example.com/caf%C3%A9%20a%FF%7F?a=&quot;1&quot;&amp;b=&lt;2&gt;\">"
    );
}
