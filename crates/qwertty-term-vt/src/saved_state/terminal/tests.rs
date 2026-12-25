use super::super::{fixture, record};
use super::*;
use crate::terminal::Options;

fn sample() -> Header {
    let mut t = Terminal::new(Options {
        cols: 10,
        rows: 3,
        max_scrollback_bytes: Some(12_345),
        ..Options::default()
    })
    .unwrap();
    t.width_px = 800;
    t.height_px = 600;
    t.scrolling_region = ScrollingRegion {
        top: 1,
        bottom: 2,
        left: 2,
        right: 8,
    };
    t.status_display = StatusDisplay::StatusLine;
    t.previous_char = Some('X' as u32);
    t.flags.shell_redraws_prompt = Redraw::Last;
    t.flags.modify_other_keys_2 = true;
    t.flags.mouse_event = MouseEvent::Button;
    t.flags.mouse_format = MouseFormat::Sgr;
    t.flags.mouse_shift_capture = MouseShiftCapture::True;
    t.flags.password_input = true;
    t.mouse_shape = MouseShape::Pointer;
    t.modes.set(Mode::DisableKeyboard, true);
    t.modes.set(Mode::InBandSizeReports, true);
    t.modes.save(Mode::InBandSizeReports);
    t.modes.set(Mode::InBandSizeReports, false);
    t.colors.background = DynamicRgb {
        default: Some(Rgb::new(1, 2, 3)),
        override_: Some(Rgb::new(4, 5, 6)),
    };
    t.colors.palette.set(7, Rgb::new(7, 8, 9));
    t.colors.palette.set(255, Rgb::new(0, 0, 0));
    t.tabstops.reset(0);
    t.tabstops.set(1);
    t.tabstops.set(9);
    t.set_pwd(b"file:///tmp/native");
    t.set_title(b"native\0title\xff");
    Header::capture(&t)
}

#[test]
fn terminal_mode_layout() {
    let h = sample();
    assert_ne!(h.current_modes & 1, 0);
    assert_eq!(h.current_modes & (1 << 41), 0);
    assert_ne!(h.saved_modes & (1 << 41), 0);
    assert_ne!(h.default_modes & (1 << 9), 0);
    assert_eq!(&MODE_NUMBERS[40..], &[2033, 2048, 5522, 9001]);
    assert_eq!(MODE_MASK.count_ones(), 44);
    for &mode in Mode::ALL {
        assert_eq!(modes().filter(|&(_, m)| mode == m).count(), 1, "{mode:?}");
    }
}

#[test]
fn terminal_header_golden() {
    let mut bytes = fixture(include_str!("../testdata/terminal-header-v1.hex"));
    assert_eq!(bytes.len(), HEADER_LEN);
    bytes.resize(HEADER_LEN + 258usize.div_ceil(8) + 768 + 32 + 8, 0);
    let h = Header::decode(&bytes).unwrap();
    assert_eq!((h.cols, h.rows), (258, 772));
    assert_eq!((h.active, h.screen_count), (1, 2));
    assert_eq!(h.previous_codepoint, Some(65));
    assert_eq!(h.cursor_default_style, CursorStyle::BlockHollow);
    assert_eq!(h.cursor_default_blink, Some(true));
    assert_eq!(h.mouse_shape, MouseShape::ZoomOut);
    assert_eq!(h.saved_modes, 1 << 41);
    assert_eq!(h.default_modes, 1 | (1 << 41));
    assert_eq!(h.background.default, Some(Rgb::new(1, 2, 3)));
    assert_eq!(h.foreground.override_, Some(Rgb::new(4, 5, 6)));
    assert_eq!(h.max_scrollback_bytes, None);
    assert_eq!(h.max_scrollback_rows, Some(0x0102030405060708));
    assert_eq!(h.encode().unwrap(), bytes);
}

#[test]
fn terminal_payload_roundtrip() {
    let h = sample();
    let bytes = h.encode().unwrap();
    assert_eq!(&bytes[103..105], &[2, 2]);
    assert_eq!(Header::decode(&bytes).unwrap(), h);
    assert_eq!(h.max_scrollback_bytes, Some(12_345));
    let mut framed = vec![];
    record::write(&mut framed, 1, &bytes).unwrap();
    assert_eq!(record::expect(&mut framed.as_slice(), 1).unwrap(), bytes);
    let complete = fixture(include_str!("../testdata/complete-v1.hex"));
    let payload = record::expect(&mut &complete[10..], 1).unwrap();
    assert_eq!(Header::decode(payload).unwrap().encode().unwrap(), payload);
}

#[test]
fn terminal_normalization() {
    let mut h = sample();
    let mut bytes = h.encode().unwrap();
    bytes[14] = 3;
    bytes[20] = 2;
    bytes[21] = 1;
    bytes[25..29].copy_from_slice(&0xd800u32.to_le_bytes());
    bytes[29..39].fill(255);
    bytes[46] = 255;
    bytes[63] = 2;
    bytes[104] |= 0xfc;
    h.scrolling_region.top = 0;
    h.status_display = StatusDisplay::Main;
    h.previous_codepoint = None;
    h.shell_redraw = Redraw::True;
    h.modify_other_keys_2 = false;
    h.cursor_default_blink = None;
    h.mouse_event = MouseEvent::None;
    h.mouse_format = MouseFormat::X10;
    h.mouse_shift_capture = MouseShiftCapture::Null;
    h.mouse_shape = MouseShape::Text;
    h.password_input = false;
    h.background.default = None;
    assert_eq!(Header::decode(&bytes).unwrap(), h);
    let mut bytes = sample().encode().unwrap();
    bytes[18] = 10;
    let region = Header::decode(&bytes).unwrap().scrolling_region;
    assert_eq!(
        (region.left, region.right, region.top, region.bottom),
        (0, 9, 1, 2)
    );
}

#[test]
fn terminal_encode_rejects_noncanonical_state() {
    let cases: &[fn(&mut Header)] = &[
        |h| h.cols = 0,
        |h| h.rows = 0,
        |h| h.scrolling_region.left = 9,
        |h| h.screen_count = 3,
        |h| h.active = 1,
        |h| h.previous_codepoint = Some(0xd800),
        |h| h.max_scrollback_bytes = Some(u64::MAX),
        |h| h.max_scrollback_rows = Some(u64::MAX),
        |h| h.current_modes = 1 << 44,
        |h| h.tabstops.clear(),
        |h| h.palette.mask.unset(7),
    ];
    let h = sample();
    let mut destination = vec![1, 2, 3];
    for mutate in cases {
        let mut invalid = h.clone();
        mutate(&mut invalid);
        assert!(
            invalid
                .encode()
                .and_then(|bytes| record::write(&mut destination, 1, &bytes))
                .is_err()
        );
        assert_eq!(destination, &[1, 2, 3]);
    }
}

#[test]
fn terminal_rejects_malformed_records() {
    let bytes = sample().encode().unwrap();
    for end in 0..bytes.len() {
        assert!(Header::decode(&bytes[..end]).is_err());
    }
    for (i, value) in [(0, 0), (2, 0), (23, 0), (23, 3)] {
        let mut invalid = bytes.clone();
        invalid[i] = value;
        assert!(Header::decode(&invalid).is_err());
    }
    let mut invalid = bytes.clone();
    let pwd_offset = HEADER_LEN + 2 + 768 + 32 + 2 * 3;
    invalid[pwd_offset..pwd_offset + 4].fill(255);
    assert!(Header::decode(&invalid).is_err());
    let mut extra = bytes.clone();
    extra.push(0);
    assert!(Header::decode(&extra).is_err());
    let mut framed = vec![];
    record::write(&mut framed, 1, &bytes).unwrap();
    framed[6] ^= 1;
    let mut input = framed.as_slice();
    assert_eq!(record::expect(&mut input, 1), Err(Error::Checksum));
    assert_eq!(input, framed);
}

#[test]
fn capture_row_limit_independently_of_byte_limit() {
    let mut t = Terminal::new(Options {
        max_scrollback_bytes: Some(12_345),
        ..Options::default()
    })
    .unwrap();
    t.screen_mut().pages.set_max_lines(Some(42));
    let h = Header::capture(&t);
    assert_eq!(h.max_scrollback_rows, Some(42));
    assert_eq!(h.max_scrollback_bytes, Some(12_345));
}

#[test]
fn explicit_cursor_can_look_identical_to_default() {
    let mut t = Terminal::new(Options::default()).unwrap();
    assert!(Header::capture(&t).cursor_is_default);
    t.set_cursor_style(crate::stream::CursorStyle::SteadyBlock);
    t.set_default_cursor_style(CursorStyle::BlockHollow);
    t.set_default_cursor_blink(None);
    let h = Header::capture(&t);
    assert!(!h.cursor_is_default);
    assert_eq!(h.cursor_default_style, CursorStyle::BlockHollow);
    assert_eq!(h.cursor_default_blink, None);
}
