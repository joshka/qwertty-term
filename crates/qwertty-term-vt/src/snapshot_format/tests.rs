use super::*;

fn complete() -> Vec<u8> {
    fixture(include_str!("testdata/complete-v1.hex"))
}

#[test]
fn complete_history_and_alternate() {
    let state = State::decode(&complete()).unwrap();
    assert_eq!(
        (state.header.cols, state.header.rows, state.header.active),
        (2, 3, 1)
    );
    assert_eq!(state.screens.len(), 2);
    let primary = &state.screens[0];
    assert_eq!(primary.rows.len(), 7);
    let first_cells: Vec<_> = primary
        .rows
        .iter()
        .filter_map(|row| row.cells.first().map(|cell| cell.content))
        .collect();
    assert_eq!(
        first_cells,
        "ABCDE".chars().map(Content::Codepoint).collect::<Vec<_>>()
    );
    assert_eq!(state.screens[1].rows.len(), 3);
    assert!(state.screens[1].history.is_empty());
}

#[test]
fn sequential_snapshots_and_transport() {
    let bytes = [complete(), complete(), b"trailing".to_vec()].concat();
    let mut input = &bytes[..];
    assert!(State::decode(input).is_err());
    let first = State::decode_prefix(&mut input).unwrap();
    assert_eq!(first, State::decode_prefix(&mut input).unwrap());
    assert_eq!(input, b"trailing");
}

#[test]
fn incremental_history_failure() {
    let bytes = complete();
    let mut input = &bytes[..];
    let mut decoder = Decoder::ready(&mut input, 0).unwrap();
    assert_eq!(decoder.state().screens[0].rows.len(), 3);
    assert_eq!(
        decoder.advance(&mut input),
        Ok(Some(Progress::Page { key: 0, rows: 2 }))
    );
    assert_eq!(decoder.advance(&mut &input[..10]), Err(Error::Truncated));
    assert_eq!(
        decoder.history_pages(0).next().unwrap()[0].cells[0].content,
        Content::Codepoint('B')
    );
    assert!(decoder.advance(&mut input).is_err());
    assert!(decoder.finish().is_err());
}

#[test]
fn invalid_order_markers_and_history_routing() {
    let bytes = complete();
    for n in 0..bytes.len() {
        assert!(State::decode(&bytes[..n]).is_err(), "length {n}");
    }
    let mut input = &bytes[..];
    let mut output = record::ENVELOPE.to_vec();
    record::envelope(&mut input).unwrap();
    while !input.is_empty() {
        let (tag, payload) = record::read(&mut input).unwrap();
        let mut bad = output.clone();
        match tag {
            4 => record::write(&mut bad, tag, &[2, 0, 0, 0, 0, 0]).unwrap(),
            5 | 6 => record::write(&mut bad, tag, &[0]).unwrap(),
            _ => record::write(&mut bad, 5, &[]).unwrap(),
        }
        bad.extend(input);
        assert!(State::decode(&bad).is_err(), "tag {tag}");
        record::write(&mut output, tag, payload).unwrap();
    }
}

#[test]
fn unknown_records_in_every_position() {
    let bytes = fixture(include_str!("testdata/unknown-records-v1.hex"));
    let state = State::decode(&bytes).unwrap();
    assert!(state.screens[0].graphics.state().is_some());
    assert_eq!(state.screens[0].history.len(), 2);
}

#[test]
fn snapshot_roundtrip_and_append() {
    for bytes in [
        complete(),
        fixture(include_str!("testdata/unknown-records-v1.hex")),
        fixture(include_str!("testdata/kitty-animation-v1.hex")),
    ] {
        let mut state = State::decode(&bytes).unwrap();
        let mut output = b"prefix".to_vec();
        state.append_to(&mut output).unwrap();
        assert_eq!(&output[..6], b"prefix");
        assert_eq!(state, State::decode(&output[6..]).unwrap());
        let saved = output.clone();
        state.continuation = b"printed".to_vec();
        assert!(state.append_to(&mut output).is_err());
        assert_eq!(output, saved);
        state.continuation.clear();
        state.screens[0].rows[0].cols = 0;
        assert!(state.append_to(&mut output).is_err());
        assert_eq!(output, saved);
    }
}

/// Generated with the vt-1.1.0 C API: terminal_new(24,4), byte scrollback
/// and continuation limits of 1 MiB, one vt_write, snapshot_encode_buf.
#[test]
fn live_reference_state() {
    use crate::stream::{Stream, TerminalHandler};
    let mut t = Terminal::new(crate::terminal::Options {
        cols: 24,
        rows: 4,
        max_scrollback_bytes: Some(1 << 20),
        ..Default::default()
    });
    // The C constructor differs from both native constructors
    // (src/terminal/c/terminal.zig:1057).
    t.flags.shell_redraws_prompt = crate::osc::Redraw::False;
    let mut stream = Stream::new(TerminalHandler::new(t));
    let input = concat!(
        "one\r\ntwo\r\nthree\r\nfour\r\n",
        "\x1b[1;31;44mred\x1b[0m 👋e\u{301}界\x1b[?25l\x1b[?1006h",
        "\x1b]8;id=test;https://x\x1b\\hello\x1b]8;;\x1b\\",
        "\x1b[?1049hsecond\x1b[31",
    );
    stream.feed(input.as_bytes());
    let bytes = fixture(include_str!("testdata/live-v1.hex"));
    let reference = State::decode(&bytes).unwrap();
    let actual = State::capture(&stream.handler.terminal);
    assert_eq!(reference.continuation, b"\x1b[31");
    assert_eq!(reference.header, actual.header);
    assert_eq!(reference.screens, actual.screens);
}

#[test]
fn cursor_style_needs_a_usable_slot_after_one_growth() {
    use crate::stream::{Stream, TerminalHandler};
    let mut stream = Stream::new(TerminalHandler::new(Terminal::new(
        crate::terminal::Options::default(),
    )));
    for (pen, capacity, valid) in [
        (true, 1u16, false),
        (true, 2, true),
        (false, 1, true),
        (true, 0, true),
    ] {
        stream.feed(if pen { b"\x1b[31m" } else { b"\x1b[0m" });
        let bytes = State::capture(&stream.handler.terminal).encode().unwrap();
        let mut input = &bytes[10..];
        let mut damaged = record::ENVELOPE.to_vec();
        while !input.is_empty() {
            let (tag, payload) = record::read(&mut input).unwrap();
            let mut payload = payload.to_vec();
            if tag == 3 {
                payload[8..10].copy_from_slice(&capacity.to_le_bytes());
            }
            record::write(&mut damaged, tag, &payload).unwrap();
        }
        assert_eq!(State::decode(&damaged).is_ok(), valid);
    }
}

#[test]
fn restore_reference_frames() {
    for bytes in [
        complete(),
        fixture(include_str!("testdata/live-v1.hex")),
        fixture(include_str!("testdata/kitty-animation-v1.hex")),
        fixture(include_str!("testdata/kitty-relative-v1.hex")),
        fixture(include_str!("testdata/kitty-loading-v1.hex")),
        fixture(include_str!("testdata/kitty-history-v1.hex")),
    ] {
        let state = State::decode(&bytes).unwrap();
        let mut terminal = state.restore().unwrap();
        let again = State::capture(&terminal);
        assert_eq!(again.header, state.header);
        assert_eq!(again.screens, state.screens);
        terminal.resize(28, 5);
        terminal.print('x' as u32);
    }
}

#[test]
fn resume_every_input_cut() {
    use crate::stream::{Stream, TerminalHandler};
    let input="abc\x1b[31m界e\u{301}\x1b]8;id=a;http://z\x1b\\link\x1b]8;;\x1b\\\r\n1\r\n2\r\n3\r\n4\r\n\x1b[?1049hq".as_bytes();
    for i in 0..=input.len() {
        let mut stream = Stream::new(TerminalHandler::new(Terminal::new(
            crate::terminal::Options {
                cols: 24,
                rows: 4,
                max_scrollback_bytes: Some(1 << 22),
                ..Default::default()
            },
        )));
        stream.set_continuation_max_bytes(1024);
        stream.feed(&input[..i]);
        let state = State::capture_stream(&stream).unwrap();
        let mut restored = State::decode(&state.encode().unwrap())
            .unwrap()
            .resume(1024)
            .unwrap();
        stream.feed(&input[i..]);
        restored.feed(&input[i..]);
        assert_eq!(
            State::capture_stream(&restored).unwrap(),
            State::capture_stream(&stream).unwrap(),
            "cut {i}"
        );
    }
}

#[test]
fn incremental_live_transport() {
    for bytes in [
        complete(),
        fixture(include_str!("testdata/kitty-animation-v1.hex")),
        fixture(include_str!("testdata/kitty-history-v1.hex")),
        fixture(include_str!("testdata/kitty-payload-in-history-v1.hex")),
    ] {
        let expected = State::decode(&bytes).unwrap();
        let transport = [bytes, b"PTY".to_vec()].concat();
        let mut input = &transport[..];
        let (mut decoder, mut terminal, suffix) =
            LiveDecoder::ready(&mut input, DecodeOptions::default()).unwrap();
        assert!(suffix.is_empty());
        assert_eq!(
            decoder.history_rows[0],
            Some(expected.screens[0].header.history_rows)
        );
        let mut pending = decoder.pending_bytes;
        while let Some(event) = decoder.advance(&mut input, &mut terminal).unwrap() {
            if let LiveProgress::Image { key, bytes, .. } = event {
                pending[key as usize] -= bytes;
            }
        }
        assert_eq!(pending, [0; 2]);
        assert_eq!(input, b"PTY");
        assert_eq!(State::capture(&terminal), expected);
    }
}

#[test]
fn incremental_resize_discards_pages_without_losing_alignment() {
    let bytes = complete();
    let mut input = &bytes[..];
    let (mut decoder, mut t, _) = LiveDecoder::ready(&mut input, Default::default()).unwrap();
    t.resize(12, 5);
    t.print('X' as u32);
    let before = State::capture(&t);
    while let Some(evt) = decoder.advance(&mut input, &mut t).unwrap() {
        assert!(matches!(evt, LiveProgress::Page { rows: 0, .. }));
    }
    assert_eq!(before, State::capture(&t));
    assert!(input.is_empty());
}

#[test]
fn single_row_margins_and_mixed_history() {
    let mut state = State::decode(&complete()).unwrap();
    state.header.active = 0;
    let r = &mut state.header.scrolling_region;
    r.top = 1;
    r.bottom = 1;
    state.screens[0].header.cursor_y = 1;
    for row in &mut state.screens[0].rows[..2] {
        row.cols = 20;
        row.cells = vec![
            Cell {
                content: Content::Codepoint('x'),
                ..Default::default()
            };
            19
        ];
    }
    let mut t = State::decode(&state.encode().unwrap())
        .unwrap()
        .restore()
        .unwrap();
    assert_eq!(State::capture(&t).screens[0].rows[0].cells.len(), 19);
    t.index();
    t.print('y' as u32);
}

#[test]
fn missing_pixels_remain_pending_after_finish() {
    let bytes = fixture(include_str!("testdata/kitty-animation-v1.hex"));
    let mut input = &bytes[10..];
    let mut out = record::ENVELOPE.to_vec();
    while !input.is_empty() {
        let (tag, payload) = record::read(&mut input).unwrap();
        if tag != 9 {
            record::write(&mut out, tag, payload).unwrap();
        }
    }
    let state = State::decode(&out).unwrap();
    let t = state.restore().unwrap();
    assert_eq!(State::capture(&t), state);
    assert!(
        t.screen()
            .kitty_images
            .images
            .values()
            .all(|i| i.pending_len.is_some())
    );
}

#[test]
fn live_reader_errors_are_distinct_and_sticky() {
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("broken"))
        }
    }
    assert!(matches!(
        LiveDecoder::ready(&mut Broken, Default::default()),
        Err(Error::Io)
    ));
    let mut huge = record::ENVELOPE.to_vec();
    huge.extend(1u16.to_le_bytes());
    huge.extend(u32::MAX.to_le_bytes());
    huge.extend([0; 4]);
    assert!(matches!(
        LiveDecoder::ready(&mut &huge[..], Default::default()),
        Err(Error::LimitExceeded)
    ));
    let bytes = complete();
    let mut input = &bytes[..];
    let (mut decoder, mut terminal, _) =
        LiveDecoder::ready(&mut input, Default::default()).unwrap();
    // Preserve progress even if the lookahead after this page fails.
    let mut next = input;
    record::expect(&mut next, 4).unwrap();
    record::expect(&mut next, 3).unwrap();
    let mut short = &input[..input.len() - next.len()];
    assert!(matches!(
        decoder.advance(&mut short, &mut terminal),
        Ok(Some(LiveProgress::Page { rows: 2, .. }))
    ));
    assert_eq!(
        decoder.advance(&mut next, &mut terminal),
        Err(Error::Truncated)
    );
    assert!(decoder.advance(&mut next, &mut terminal).is_err());
}

#[test]
fn limits_and_cursor_survive_resize_and_more_input() {
    use crate::screen::cursor::CursorStyle;
    let mut t = Terminal::new(crate::terminal::Options {
        cols: 20,
        rows: 4,
        max_scrollback_bytes: Some(1 << 20),
        default_cursor_style: CursorStyle::Bar,
        default_cursor_blink: Some(true),
        ..Default::default()
    });
    t.screen_mut().pages.set_max_lines(Some(3));
    t.set_cursor_style(crate::stream::CursorStyle::SteadyBlock);
    let mut restored = State::decode(&State::capture(&t).encode().unwrap())
        .unwrap()
        .restore()
        .unwrap();
    for term in [&mut t, &mut restored] {
        term.resize(12, 3);
        term.set_cursor_style(crate::stream::CursorStyle::Default);
        for c in b"abcdefghijklmno" {
            term.print((*c).into());
            term.index();
        }
        assert!(term.screen().pages.total_rows() <= 6);
        assert_eq!(term.screen().cursor.cursor_style, CursorStyle::Bar);
    }
    assert_eq!(State::capture(&restored), State::capture(&t));
}
