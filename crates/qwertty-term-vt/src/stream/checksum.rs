//! DECRQCRA and XTCHECKSUM, ported from `src/terminal/xt_checksum.zig` at
//! `58deb5fb9`. The reference follows xterm's [xtermCheckRect] and [CSBITS],
//! including the treatment of undrawn cells and the unused sixth flag.
//!
//! [xtermCheckRect]: https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-411/screen.c#L3162-L3290
//! [CSBITS]: https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-411/ptyx.h#L488-L496

use super::{Handler, Mode, Terminal, warn};
use crate::page::style::{Flags, Underline};
use crate::page::{Cell, Wide};
use crate::pagelist::{CellSubset, Direction};
use crate::parser::Csi;
use crate::point::Point;
use crate::screen::selection::Selection;

const POSITIVE: u8 = 1;
const NO_ATTRIBUTES: u8 = 2;
const NO_TRIM: u8 = 4;
const UNDRAWN: u8 = 8;
const FULL: u8 = 16;

/// A DECRQCRA rectangle in one-based coordinates. Zero denotes an omitted
/// parameter. The page argument is ignored because there is only one page.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChecksumRequest {
    pub id: u16,
    pub top: u16,
    pub left: u16,
    pub bottom: u16,
    pub right: u16,
}

pub(super) fn dispatch(handler: &mut impl Handler, input: &Csi<'_>) {
    let params = input.params;
    match input.intermediates {
        b"*" if params.len() <= 6 => {
            let mut values = [0; 6];
            values[..params.len()].copy_from_slice(params);
            let [id, _, top, left, bottom, right] = values;
            handler.request_xt_checksum(ChecksumRequest {
                id,
                top,
                left,
                bottom,
                right,
            });
        }
        b"#" if params.len() <= 1 => {
            let bits = params.first().copied().unwrap_or_default();
            handler.xt_checksum_extension((bits & 0x1f) as u8);
        }
        b"*" => warn(handler, format_args!("invalid DECRQCRA command: {input}")),
        b"#" => warn(handler, format_args!("invalid XTCHECKSUM command: {input}")),
        _ => warn(
            handler,
            format_args!("ignoring unimplemented CSI y: {input}"),
        ),
    }
}

impl Terminal {
    /// Compute a checksum using the current XTCHECKSUM flags.
    pub fn rect_xt_checksum(&self, request: ChecksumRequest) -> u16 {
        request.compute(self, self.flags.xt_checksum)
    }
}

impl ChecksumRequest {
    fn selection(self, terminal: &Terminal) -> Option<Selection> {
        let pages = &terminal.screen().pages;
        let (cols, rows) = (pages.cols(), pages.rows());
        if cols == 0 || rows == 0 {
            return None;
        }
        let (x, y) = if terminal.modes.get(Mode::Origin) {
            (
                terminal.scrolling_region.left,
                terminal.scrolling_region.top,
            )
        } else {
            (0, 0)
        };
        // DECOM offsets the rectangle but its outer limit is still the screen.
        let limit = |n: u16, default: u16, margin, size| {
            let n = if n == 0 { default } else { n };
            n.saturating_add(margin).min(size) - 1
        };
        let left = limit(self.left, 1, x, cols);
        let right = limit(self.right, cols, x, cols);
        let top = limit(self.top, 1, y, rows);
        let bottom = limit(self.bottom, rows, y, rows);
        if top > bottom || left > right {
            return None;
        }
        Some(Selection::init(
            pages.pin(Point::active(left, top.into()))?,
            pages.pin(Point::active(right, bottom.into()))?,
            true,
        ))
    }

    pub(super) fn reply(self, terminal: &Terminal) -> String {
        let sum = terminal.rect_xt_checksum(self);
        format!("\x1bP{}!~{sum:04X}\x1b\\", self.id)
    }

    fn compute(self, terminal: &Terminal, flags: u8) -> u16 {
        let Some(selection) = self.selection(terminal) else {
            return 0;
        };
        let pages = &terminal.screen().pages;
        let tl = selection.top_left(pages);
        let br = selection.bottom_right(pages);
        let mut sum = 0u16;
        let mut first = true;
        // SAFETY: both untracked pins come from this immutable page list. Each
        // row, its cells, live style IDs and grapheme slices remain valid for
        // the walk. Only pointers into the row's own page are used for lookups.
        unsafe {
            let mut rows = tl.row_iterator(Direction::RightDown, Some(br));
            while let Some(row) = rows.next() {
                let page = pages.node_data(row.node);
                let cells = &*row.cells(CellSubset::All);
                // During reflow individual pages can be narrower than the screen.
                let start = usize::from(tl.x()).min(cells.len());
                let end = (usize::from(br.x()) + 1).min(cells.len());
                for cell in &cells[start..end] {
                    let Some(mut value) = cell_value(*cell, flags) else {
                        continue;
                    };
                    let style = if cell.style_id() == crate::page::style::DEFAULT_ID {
                        Flags::default()
                    } else {
                        (*page.style_by_id(cell.style_id())).flags
                    };
                    if flags & NO_ATTRIBUTES == 0 {
                        value = value.wrapping_add(attributes(*cell, style));
                    }
                    if flags & NO_TRIM != 0 || first || value != 0x20 || extended(style) {
                        sum = sum.wrapping_add(value);
                    }
                    // Only untrimmed DEC mode includes combining codepoints.
                    if flags & (NO_TRIM | FULL) == NO_TRIM
                        && cell.has_grapheme()
                        && let Some(cps) = page.lookup_grapheme(cell)
                    {
                        for &cp in &*cps {
                            sum = sum.wrapping_add(cp as u16);
                        }
                    }
                    first = false;
                }
                // A leading space is significant only on the first row.
                first = false;
            }
        }
        if flags & POSITIVE != 0 {
            sum
        } else {
            sum.wrapping_neg()
        }
    }
}

fn cell_value(cell: Cell, flags: u8) -> Option<u16> {
    if cell.wide() == Wide::SpacerTail {
        return (flags & FULL == 0).then_some(0x1b);
    }
    if !cell.has_text() {
        return (flags & (NO_TRIM | UNDRAWN) != 0).then_some(0x20);
    }
    let cp = cell.codepoint();
    if flags & FULL != 0 {
        return Some(cp as u16);
    }
    // xtermCharSetDec for ASCII, applied to the translated character.
    Some(match cp {
        0x7f | 0xff => 0,
        0x20..=0x7e | 0x80..=0x9f | 0xa1..=0xfe => (cp & 0x7f) as u16,
        _ => 0x1b,
    })
}

fn attributes(cell: Cell, style: Flags) -> u16 {
    (u16::from(cell.protected()) << 2)
        | (u16::from(style.invisible) << 3)
        | (u16::from(style.underline != Underline::None) << 4)
        | (u16::from(style.inverse) << 5)
        | (u16::from(style.blink) << 6)
        | (u16::from(style.bold) << 7)
}

// These styles keep a space from being trimmed even with NO_ATTRIBUTES.
fn extended(style: Flags) -> bool {
    style.faint || style.italic || style.strikethrough || style.underline == Underline::Double
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{Stream, TerminalHandler};
    use crate::terminal::Options;

    fn stream() -> Stream<TerminalHandler> {
        let terminal = Terminal::new(Options {
            cols: 10,
            rows: 5,
            ..Default::default()
        })
        .unwrap();
        Stream::new(TerminalHandler::new(terminal))
    }

    #[derive(Default)]
    struct Spy {
        requests: Vec<ChecksumRequest>,
        flags: Vec<u8>,
    }

    impl Handler for Spy {
        fn request_xt_checksum(&mut self, request: ChecksumRequest) {
            self.requests.push(request);
        }

        fn xt_checksum_extension(&mut self, flags: u8) {
            self.flags.push(flags);
        }
    }

    #[test]
    fn decrqcra_dispatch() {
        let mut s = Stream::new(Spy::default());
        s.feed(b"\x1b[7;1;2;3;4;5*y\x1b[7*y\x1b[*y\x1b[1;1;2;3*y");
        s.feed(b"\x1b[1;1;1;1;1;1;1*y\x1b[1;1;1;1;1;1y\x1b[1;1;1;1;1;1\"y");
        assert_eq!(
            s.handler.requests,
            [
                ChecksumRequest {
                    id: 7,
                    top: 2,
                    left: 3,
                    bottom: 4,
                    right: 5
                },
                ChecksumRequest {
                    id: 7,
                    ..Default::default()
                },
                ChecksumRequest::default(),
                ChecksumRequest {
                    id: 1,
                    top: 2,
                    left: 3,
                    ..Default::default()
                },
            ]
        );
    }

    #[test]
    fn xtchecksum_dispatch() {
        let mut s = Stream::new(Spy::default());
        s.feed(b"\x1b[#y\x1b[0#y\x1b[5#y\x1b[48#y\x1b[1;2#y");
        assert_eq!(s.handler.flags, [0, 0, POSITIVE | NO_TRIM, FULL]);
    }

    #[test]
    fn decrqcra_disabled() {
        let mut s = stream();
        s.feed(b"hello\x1b[1#y\x1b[1;1;1;1;1;5*y");
        assert!(s.handler.take_output().is_empty());
        // Enabling reports later must not honor the earlier XTCHECKSUM.
        s.handler.set_xt_checksum_reporting(true);
        s.feed(b"\x1b[1*y");
        assert_eq!(s.handler.take_output(), b"\x1bP1!~FDEC\x1b\\");
    }

    #[test]
    fn decrqcra_enabled() {
        let mut s = stream();
        s.handler.set_xt_checksum_reporting(true);
        s.feed(b"hello\x1b[3;1;1;1;1;5*y");
        assert_eq!(s.handler.take_output(), b"\x1bP3!~FDEC\x1b\\");
        s.feed(b"\x1b[1#y\x1b[4;1;1;1;1;5*y");
        assert_eq!(s.handler.take_output(), b"\x1bP4!~0214\x1b\\");
        s.feed(b"\x1bchello\x1b[5;1;1;1;1;5*y");
        assert_eq!(s.handler.take_output(), b"\x1bP5!~FDEC\x1b\\");
    }

    #[test]
    fn encode() {
        let mut s = stream();
        s.handler.set_xt_checksum_reporting(true);
        s.feed("\u{10001}\x1b[16#y\x1b[65535*y".as_bytes());
        assert_eq!(s.handler.take_output(), b"\x1bP65535!~FFFF\x1b\\");
        s.feed(b"\x1bc\x1b[1#y\x1b[1*y");
        assert_eq!(s.handler.take_output(), b"\x1bP1!~0000\x1b\\");
    }

    #[test]
    fn all_variants_match_vt_1_1() {
        // Captured with GHOSTTY_TERMINAL_OPT_XT_CHECKSUM_REPORT enabled
        // against libghostty-vt 58deb5fb9 on a 10 x 5 terminal.
        let expected = [
            "FC7C", "0384", "FEDC", "0124", "F8FB", "0705", "FB3B", "04C5", "FC7C", "0384", "FEDC",
            "0124", "F8FB", "0705", "FB3B", "04C5", "9277", "6D89", "9447", "6BB9", "91F7", "6E09",
            "93A7", "6C59", "9277", "6D89", "9447", "6BB9", "91F7", "6E09", "93A7", "6C59",
        ];
        let mut s = stream();
        s.handler.set_xt_checksum_reporting(true);
        s.feed("\x1b[?2027h\x1b[1;4me\u{301} 橋\x1b[0;3m é".as_bytes());
        for (flags, sum) in expected.iter().enumerate() {
            s.feed(format!("\x1b[{flags}#y\x1b[{flags};1;1;1;1;10*y").as_bytes());
            assert_eq!(
                s.handler.take_output(),
                format!("\x1bP{flags}!~{sum}\x1b\\").as_bytes()
            );
        }
    }

    #[test]
    fn selection_defaults_and_clamping() {
        let s = stream();
        let t = &s.handler.terminal;
        let pages = &t.screen().pages;
        let sel = ChecksumRequest::default().selection(t).unwrap();
        assert!(sel.rectangle);
        assert!(sel.start().eql(pages.pin(Point::active(0, 0)).unwrap()));
        assert!(sel.end().eql(pages.pin(Point::active(9, 4)).unwrap()));
        let req = ChecksumRequest {
            top: 2,
            left: 3,
            bottom: 99,
            right: 99,
            ..Default::default()
        };
        let sel = req.selection(t).unwrap();
        assert!(sel.start().eql(pages.pin(Point::active(2, 1)).unwrap()));
        assert!(sel.end().eql(pages.pin(Point::active(9, 4)).unwrap()));
    }

    #[test]
    fn selection_origin_mode() {
        let mut s = stream();
        s.feed(b"\x1b[2;4r\x1b[?69h\x1b[3;9s\x1b[?6h");
        let t = &s.handler.terminal;
        let pages = &t.screen().pages;
        let sel = ChecksumRequest::default().selection(t).unwrap();
        let origin = pages.pin(Point::active(2, 1)).unwrap();
        assert!(sel.start().eql(origin));
        assert!(sel.end().eql(pages.pin(Point::active(9, 4)).unwrap()));
        let req = ChecksumRequest {
            top: 1,
            left: 1,
            bottom: 1,
            right: 1,
            ..Default::default()
        };
        let sel = req.selection(t).unwrap();
        assert!(sel.start().eql(origin));
        assert!(sel.end().eql(origin));
        let req = ChecksumRequest {
            bottom: u16::MAX,
            right: u16::MAX,
            ..req
        };
        assert!(
            req.selection(t)
                .unwrap()
                .end()
                .eql(pages.pin(Point::active(9, 4)).unwrap())
        );
    }

    #[test]
    fn dec_trims_blanks_and_skips_undrawn_cells() {
        let mut s = stream();
        s.feed(b"a b");
        let t = &s.handler.terminal;
        let req = ChecksumRequest {
            bottom: 1,
            ..Default::default()
        };
        assert_eq!(req.compute(t, 0), 195u16.wrapping_neg());
        assert_eq!(req.compute(t, POSITIVE), 195);
        assert_eq!(req.compute(t, POSITIVE | NO_TRIM), 195 + 8 * 32);
        assert_eq!(req.compute(t, POSITIVE | UNDRAWN), 195);
    }

    #[test]
    fn dec_counts_a_leading_space() {
        let mut s = stream();
        s.feed(b" a\r\n b");
        assert_eq!(
            ChecksumRequest::default().compute(&s.handler.terminal, POSITIVE),
            32 + 97 + 98
        );
    }

    #[test]
    fn empty_rectangle() {
        let mut s = stream();
        s.handler.set_xt_checksum_reporting(true);
        s.feed(b"abc\x1b[1;1;1;3;1;2*y\x1b[2;1;3;1;2;2*y");
        assert_eq!(
            s.handler.take_output(),
            b"\x1bP1!~0000\x1b\\\x1bP2!~0000\x1b\\"
        );
    }

    #[test]
    fn rectangle_bounds() {
        let mut s = stream();
        s.feed(b"abc\r\ndef\r\nghi");
        let req = ChecksumRequest {
            top: 2,
            left: 2,
            bottom: 3,
            right: 3,
            ..Default::default()
        };
        assert_eq!(
            req.compute(&s.handler.terminal, POSITIVE),
            101 + 102 + 104 + 105
        );
    }

    #[test]
    fn attributes() {
        let mut s = stream();
        s.feed(b"\x1b[1;4ma\x1b[0;7;5m \x1b[0;8m\x1b[1\"qb");
        let t = &s.handler.terminal;
        let req = ChecksumRequest::default();
        assert_eq!(
            req.compute(t, POSITIVE),
            97 + 0x80 + 0x10 + 32 + 0x20 + 0x40 + 98 + 8 + 4
        );
        assert_eq!(req.compute(t, POSITIVE | NO_ATTRIBUTES), 97 + 98);
    }

    #[test]
    fn extended_attributes_keep_a_space() {
        let mut s = stream();
        s.feed(b"a\x1b[3m ");
        assert_eq!(
            ChecksumRequest::default().compute(&s.handler.terminal, POSITIVE),
            97 + 32
        );
    }

    #[test]
    fn dec_8_bit_values() {
        let mut s = stream();
        s.feed("é€".as_bytes());
        let t = &s.handler.terminal;
        let req = ChecksumRequest::default();
        assert_eq!(req.compute(t, POSITIVE), 0x69 + 0x1b);
        assert_eq!(req.compute(t, POSITIVE | FULL), 0xe9 + 0x20ac);
    }

    #[test]
    fn wide_characters() {
        let mut s = stream();
        s.feed("橋".as_bytes());
        let t = &s.handler.terminal;
        let req = ChecksumRequest::default();
        assert_eq!(req.compute(t, POSITIVE), 0x1b + 0x1b);
        assert_eq!(req.compute(t, POSITIVE | FULL), 0x6a4b);
    }

    #[test]
    fn combining_marks() {
        let mut s = stream();
        s.feed("\x1b[?2027he\u{301}".as_bytes());
        let t = &s.handler.terminal;
        let req = ChecksumRequest {
            bottom: 1,
            right: 1,
            ..Default::default()
        };
        assert_eq!(req.compute(t, POSITIVE), 101);
        assert_eq!(req.compute(t, POSITIVE | NO_TRIM), 101 + 0x301);
        assert_eq!(req.compute(t, POSITIVE | NO_TRIM | FULL), 101);
    }
}
