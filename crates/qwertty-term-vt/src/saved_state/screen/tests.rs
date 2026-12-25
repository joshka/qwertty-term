use super::*;
use crate::page::style::{Color, Underline};
use crate::saved_state::{Content, Decoder, State, fixture, record};
use crate::screen::Options;
use crate::terminal::{self, Terminal};

fn golden() -> Vec<u8> {
    let mut bytes = fixture(include_str!("../testdata/screen-header-v1.hex"));
    bytes.extend(fixture(include_str!(
        "../testdata/screen-saved-cursor-v1.hex"
    )));
    bytes.push(0); // no active hyperlink
    bytes
}

fn screen() -> Screen {
    Screen::init(Options {
        cols: 4,
        rows: 2,
        max_scrollback_bytes: Some(0),
        ..Default::default()
    })
}

#[test]
fn screen_and_saved_cursor_golden() {
    let bytes = golden();
    let h = ScreenHeader::decode(&bytes, u16::MAX, u16::MAX).unwrap();
    assert_eq!(h.key, 1);
    assert_eq!(h.page_count, 0x203);
    assert_eq!(h.history_rows, 0x0102030405060708);
    assert_eq!((h.cursor_x, h.cursor_y), (0x405, 0x607));
    assert_eq!(h.cursor_style, CursorStyle::BlockHollow);
    assert!(h.pending_wrap && !h.protected && h.semantic_content_clear_eol);
    assert_eq!(h.semantic_content, SemanticContent::Prompt);
    assert_eq!(h.cursor_pen.bg_color, Color::Palette(127));
    assert_eq!(h.cursor_pen.flags.underline, Underline::Curly);
    assert_eq!(h.hyperlink_implicit_id, 0x0a0b0c0d);
    assert_eq!(
        h.charset.charsets,
        CharsetArray {
            g0: Charset::Utf8,
            g1: Charset::Ascii,
            g2: Charset::British,
            g3: Charset::DecSpecial,
        }
    );
    assert_eq!(
        (h.charset.gl, h.charset.gr, h.charset.single_shift),
        (Slots::G1, Slots::G3, Some(Slots::G2))
    );
    assert_eq!(h.protected_mode, ProtectedMode::Dec);
    assert_eq!(h.kitty_keyboard_index, 7);
    assert_eq!(h.kitty_keyboard_flags, [1, 2, 4, 8, 16, 31, 0, 17]);
    assert_eq!(h.semantic_click, SemanticClick::Cl(Click::SmartVertical));
    let saved = h.saved_cursor.as_ref().unwrap();
    assert_eq!((saved.x, saved.y), (0x102, 0x304));
    assert_eq!(saved.charset, h.charset);
    assert!(saved.protected && saved.pending_wrap && saved.origin);
    assert_eq!(h.encode().unwrap(), bytes);
}

#[test]
fn screen_enum_and_flag_layouts() {
    let mut h = ScreenHeader::decode(&golden(), 4, 2).unwrap();
    for (i, shape) in [
        CursorStyle::Bar,
        CursorStyle::Block,
        CursorStyle::Underline,
        CursorStyle::BlockHollow,
    ]
    .into_iter()
    .enumerate()
    {
        h.cursor_style = shape;
        assert_eq!(h.encode().unwrap()[16], i as u8);
    }
    for (i, mode) in [ProtectedMode::Off, ProtectedMode::Iso, ProtectedMode::Dec]
        .into_iter()
        .enumerate()
    {
        h.protected_mode = mode;
        assert_eq!(h.encode().unwrap()[40], i as u8);
    }
    for click in [[0, 0], [1, 0], [1, 1], [2, 0], [2, 1], [2, 2], [2, 3]] {
        h.semantic_click = decode_click(click);
        assert_eq!(h.encode().unwrap()[50..52], click);
    }
    for bits in 0..=u16::MAX {
        let encoded = u16::from_le_bytes(encode_charset(decode_charset(bits)));
        let mask = if (bits >> 12) & 7 > 4 { 0x0fff } else { 0x7fff };
        assert_eq!(encoded, bits & mask);
    }
    let mut bytes = golden();
    for bits in 0..=u8::MAX {
        bytes[17] = bits;
        bytes[73] = bits;
        let decoded = ScreenHeader::decode(&bytes, 4, 2).unwrap();
        let encoded = decoded.encode().unwrap();
        let mask = if bits & 12 == 12 { 0x13 } else { 0x1f };
        assert_eq!(encoded[17], bits & mask);
        assert_eq!(encoded[73], bits & 7);
    }
}

#[test]
fn screen_rejects_truncation_and_invalid_structure() {
    let mut bytes = golden();
    for n in 0..bytes.len() {
        assert_eq!(
            ScreenHeader::decode(&bytes[..n], 4, 2),
            Err(Error::Truncated)
        );
    }
    for (cols, rows) in [(0, 1), (1, 0)] {
        assert!(ScreenHeader::decode(&bytes, cols, rows).is_err());
    }
    bytes[0] = 2;
    assert!(ScreenHeader::decode(&bytes, 4, 2).is_err());
    bytes[..4].fill(0);
    assert!(ScreenHeader::decode(&bytes, 4, 2).is_err());
    let mut h = ScreenHeader::capture(&screen(), 0);
    h.kitty_keyboard_index = 8;
    assert!(h.encode().is_err());
    h.kitty_keyboard_index = 7;
    h.kitty_keyboard_flags[3] = 32;
    assert!(h.encode().is_err());
}

#[test]
fn screen_normalizes_unknown_values() {
    let mut bytes = golden();
    bytes[16..19].copy_from_slice(&[4, 255, 3]);
    bytes[39..42].copy_from_slice(&[0xd0, 3, 8]);
    bytes[42..50].fill(255);
    bytes[52] = 2;
    bytes[57] = 3;
    bytes[73] = 0xf9;
    bytes[75] = 0xd0;
    for click in [[3, 255], [0, 1], [1, 2], [2, 4]] {
        bytes[50..52].copy_from_slice(&click);
        let h = ScreenHeader::decode(&bytes, 4, 2).unwrap();
        assert_eq!(h.cursor_style, CursorStyle::Block);
        assert!(h.pending_wrap && h.protected && h.semantic_content_clear_eol);
        assert_eq!(h.semantic_content, SemanticContent::Output);
        assert_eq!(h.cursor_pen, Style::default());
        assert_eq!(h.charset.single_shift, None);
        assert_eq!(h.protected_mode, ProtectedMode::Off);
        assert_eq!(h.kitty_keyboard_index, 0);
        assert_eq!(h.kitty_keyboard_flags, [31; 8]);
        assert_eq!(h.semantic_click, SemanticClick::None);
        let saved = h.saved_cursor.unwrap();
        assert_eq!(saved.pen, Style::default());
        assert!(saved.protected && !saved.pending_wrap && !saved.origin);
        assert_eq!(saved.charset.single_shift, None);
    }
}

#[test]
fn screen_cursor_hyperlink_is_record_bounded() {
    let h = ScreenHeader::capture(&screen(), 0);
    let mut bytes = h.encode().unwrap();
    assert_eq!(bytes.len(), 54);
    assert_eq!(bytes[52..], [0, 0]);
    assert_eq!(ScreenHeader::decode(&bytes, 4, 2).unwrap(), h);
    bytes.push(1);
    assert!(ScreenHeader::decode(&bytes, 4, 2).is_err());
    bytes.truncate(53);
    for invalid in [
        &[3, 1, 1][..],
        &[1, 0],
        &[1, 0, 0, 0, 0, 0, 0, 0, 0],
        &[2, 0, 0, 0, 0, 1, 0, 0, 0, 1],
    ] {
        let payload = [bytes.as_slice(), invalid].concat();
        assert_eq!(ScreenHeader::decode(&payload, 4, 2).unwrap(), h);
    }
}

fn terminal(cols: u16, rows: u16) -> Terminal {
    Terminal::new(terminal::Options {
        cols,
        rows,
        max_scrollback_bytes: Some(0),
        ..Default::default()
    })
    .unwrap()
}

// Build fresh record checksums around intentionally malformed or mixed-width
// payloads that a validating encoder cannot produce from a live terminal.
fn framed(t: &Terminal, header: &[u8], page: &[u8]) -> Vec<u8> {
    let mut out = record::ENVELOPE.to_vec();
    let terminal = State::capture(t).header.encode().unwrap();
    record::write(&mut out, 1, &terminal).unwrap();
    record::write(&mut out, 2, header).unwrap();
    record::write(&mut out, 3, page).unwrap();
    record::write(&mut out, 7, &[]).unwrap();
    record::write(&mut out, 5, &[]).unwrap();
    record::write(&mut out, 4, &[0; 6]).unwrap();
    record::write(&mut out, 6, &[]).unwrap();
    out
}

fn empty_page(cols: u16, rows: u16) -> Vec<u8> {
    let mut page = vec![0; 20 + usize::from(rows) * 3 + 4];
    page[..2].copy_from_slice(&cols.to_le_bytes());
    page[2..4].copy_from_slice(&rows.to_le_bytes());
    page[8..10].copy_from_slice(&16u16.to_le_bytes());
    page
}

#[test]
fn framed_screen_rejects_invalid_and_incomplete_sequences() {
    let t = terminal(2, 2);
    let mut h = ScreenHeader::capture(t.screen(), 0).encode().unwrap();
    let page = empty_page(2, 2);
    let valid = framed(&t, &h, &page);
    assert_eq!(State::decode(&valid).unwrap(), State::capture(&t));
    let mut remaining = valid.as_slice();
    record::envelope(&mut remaining).unwrap();
    record::expect(&mut remaining, 1).unwrap();
    for n in valid.len() - remaining.len()..valid.len() {
        assert!(State::decode(&valid[..n]).is_err());
    }
    assert!(State::decode(&framed(&t, &h, &empty_page(2, 1))).is_err());
    for count in [0u16, 2, u16::MAX] {
        h[2..4].copy_from_slice(&count.to_le_bytes());
        assert!(State::decode(&framed(&t, &h, &page)).is_err());
    }
}

#[test]
fn framed_screen_discards_empty_cursor_and_cell_links() {
    let t = terminal(1, 1);
    let mut h = ScreenHeader::capture(t.screen(), 0).encode().unwrap();
    h.pop();
    let empty_uri = [1, 1, 0, 0, 0, 0, 0, 0, 0]; // implicit id 1, zero-length URI
    h.extend(empty_uri);
    let mut page = empty_page(1, 1);
    page.truncate(20);
    page[6..8].copy_from_slice(&1u16.to_le_bytes());
    page[10..12].copy_from_slice(&512u16.to_le_bytes());
    page.extend(1u16.to_le_bytes());
    page.extend(empty_uri);
    page.extend([0x30, 1, 0]);
    page.extend(((u64::from(b'A') << 2) | (1 << 45) | (1 << 48)).to_le_bytes());
    page.extend(0u32.to_le_bytes());
    let decoded = State::decode(&framed(&t, &h, &page)).unwrap();
    let s = &decoded.screens[0];
    assert_eq!(s.header.cursor_hyperlink, None);
    let cell = &s.rows[0].cells[0];
    assert_eq!(cell.content, Content::Codepoint('A'));
    assert_eq!(cell.link, None);
}

#[test]
fn screen_captures_minimal_complete_page_suffix() {
    let page_rows = crate::page::Capacity::std().adjust_cols(80).unwrap().rows;
    let mut t = Terminal::new(terminal::Options {
        cols: 80,
        rows: page_rows + 1,
        max_scrollback_bytes: Some(usize::MAX),
        ..Default::default()
    })
    .unwrap();
    t.screen_mut().cursor_absolute(0, page_rows);
    for _ in 0..=page_rows {
        t.linefeed();
    }
    let state = State::capture(&t);
    let s = &state.screens[0];
    assert_eq!(s.header.history_rows, u64::from(page_rows) + 1);
    assert_eq!(s.header.page_count, 2);
    assert_eq!(s.history, [page_rows]);
    assert_eq!(s.active, [page_rows, 2]);
    let encoded = state.encode().unwrap();
    let mut input = encoded.as_slice();
    let decoder = Decoder::ready(&mut input, 0).unwrap();
    assert_eq!(
        decoder.state().screens[0].rows,
        s.rows[usize::from(page_rows)..]
    );
    assert_eq!(State::decode(&encoded).unwrap(), state);
}

#[test]
fn screen_clamps_cursor_to_page_after_decoding() {
    let t = terminal(8, 1);
    let mut header = ScreenHeader::capture(t.screen(), 0);
    header.cursor_x = u16::MAX;
    header.pending_wrap = true;
    let h = header.encode().unwrap();
    for cols in [4, 8, 12] {
        let bytes = framed(&t, &h, &empty_page(cols, 1));
        let decoded = State::decode(&bytes).unwrap();
        assert_eq!(decoded.screens[0].header.cursor_x, cols - 1);
    }
}
