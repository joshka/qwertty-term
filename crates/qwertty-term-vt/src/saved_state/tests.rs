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
    })
    .unwrap();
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
    let mut stream = Stream::new(TerminalHandler::new(
        Terminal::new(crate::terminal::Options::default()).unwrap(),
    ));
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
        let mut stream = Stream::new(TerminalHandler::new(
            Terminal::new(crate::terminal::Options {
                cols: 24,
                rows: 4,
                max_scrollback_bytes: Some(1 << 22),
                ..Default::default()
            })
            .unwrap(),
        ));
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
    assert_eq!(
        State::capture(&t).screens[0].rows[0].cells.len(),
        t.cols.into()
    );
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
    // Without the data, the length is damaged.
    assert!(matches!(
        LiveDecoder::ready(&mut &huge[..], Default::default()),
        Err(Error::Truncated)
    ));
    let mut endless = std::io::Read::chain(&huge[..], std::io::repeat(0));
    assert!(matches!(
        LiveDecoder::ready(&mut endless, Default::default()),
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
    })
    .unwrap();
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
        // One standard page of history is always allowed, whatever the limit.
        assert_eq!(term.screen().pages.explicit_max_lines(), 3);
        assert_eq!(term.screen().pages.total_rows(), 16);
        assert_eq!(term.screen().cursor.cursor_style, CursorStyle::Bar);
    }
    assert_eq!(State::capture(&restored), State::capture(&t));
}

mod after_restore {
    use super::*;
    use crate::kitty::animation::State as Playback;
    use crate::page::Wide;
    use crate::page::style::Style;
    use crate::stream::{Stream, TerminalHandler};
    use crate::terminal::Options;

    fn plain(cols: u16, rows: u16) -> State {
        State::capture(
            &Terminal::new(Options {
                cols,
                rows,
                max_scrollback_bytes: Some(1 << 22),
                ..Default::default()
            })
            .unwrap(),
        )
    }

    fn text(c: char, n: usize) -> Vec<Cell> {
        let cell = Cell {
            content: Content::Codepoint(c),
            ..Default::default()
        };
        vec![cell; n]
    }

    fn with_history(cols: u16, history: u16) -> State {
        let mut s = plain(cols, 4);
        let sc = &mut s.screens[0];
        let row = Row {
            cols: history,
            wrap: false,
            wrap_continuation: false,
            semantic_prompt: crate::page::SemanticPrompt::None,
            cells: text('n', history.into()),
        };
        for r in &mut sc.rows {
            r.cells = text('a', 1);
        }
        sc.rows.insert(0, row);
        sc.history = vec![1];
        sc.header.history_rows = 1;
        sc.header.cursor_y = 3;
        State::decode(&s.encode().unwrap()).unwrap()
    }

    fn live(state: &State) -> (Terminal, usize) {
        let bytes = state.encode().unwrap();
        let mut input = &bytes[..];
        let (mut d, mut t, _) = LiveDecoder::ready(&mut input, Default::default()).unwrap();
        let mut rows = 0;
        while let Some(p) = d.advance(&mut input, &mut t).unwrap() {
            if let LiveProgress::Page { rows: n, .. } = p {
                rows += n;
            }
        }
        (t, rows)
    }

    fn assert_active_width(t: &Terminal) {
        for y in 0..t.rows {
            let pin = t
                .screen()
                .pages
                .pin(crate::point::Point::active(t.cols - 1, y.into()));
            assert!(pin.is_some(), "active row {y} is narrower than the screen");
        }
    }

    #[test]
    fn narrow_or_wide_history_survives_every_resize() {
        for history in [1, 5, 15, 20, 40] {
            let state = with_history(20, history);
            for wrap in [true, false] {
                for (cols, rows) in [(20, 5), (10, 4), (30, 5), (10, 5), (4, 6), (30, 2)] {
                    for t in [state.restore().unwrap(), live(&state).0] {
                        let mut s = Stream::new(TerminalHandler::new(t));
                        s.feed(if wrap { b"\x1b[?7h" } else { b"\x1b[?7l" });
                        s.handler.terminal.resize(cols, rows);
                        assert_active_width(&s.handler.terminal);
                        s.feed(format!("\x1b[1;{cols}HZ\r\n\n\n\n\n\n\nend").as_bytes());
                        s.handler.terminal.resize(cols + 7, rows + 3);
                        assert_active_width(&s.handler.terminal);
                        s.feed(format!("\x1b[1;{}HZ", cols + 7).as_bytes());
                    }
                }
            }
        }
    }

    #[test]
    fn widened_history_keeps_its_text() {
        let mut t = with_history(20, 5).restore().unwrap();
        t.resize(20, 5);
        let rows = State::capture(&t).screens.remove(0).rows;
        assert_eq!((rows[0].cols, &rows[0].cells), (20, &text('n', 5)));
    }

    #[test]
    #[cfg(not(feature = "slow_runtime_safety"))] // Rechecks 90,000 cells per write.
    fn large_pages_do_not_overflow_reference_counts() {
        let bold = Style {
            flags: crate::page::style::Flags {
                bold: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let link = Some(std::sync::Arc::new(
            crate::page::hyperlink::LinkKey::Implicit(1, b"https://example.com".to_vec()),
        ));
        let mut s = plain(300, 300);
        let sc = &mut s.screens[0];
        for r in &mut sc.rows {
            r.cells = text('a', 300);
            for c in &mut r.cells {
                c.style = bold;
                c.link = link.clone();
            }
        }
        sc.active = vec![300];
        sc.header.page_count = 1;
        let t = s.restore().unwrap();
        assert_eq!(State::capture(&t).screens[0].rows, s.screens[0].rows);
        let mut out = Stream::new(TerminalHandler::new(t));
        out.feed(b"\x1b[1mx\x1b[250;1H\x1b[1J\x1b[3mx\x1b[4mx\x1b[7mx");
        let rows = State::capture(&out.handler.terminal).screens.remove(0).rows;
        assert_eq!(rows[299], s.screens[0].rows[299]);
    }

    #[test]
    fn large_history_pages_are_kept_or_dropped_whole() {
        let mut s = plain(300, 4);
        let sc = &mut s.screens[0];
        let mut row = sc.rows[0].clone();
        row.cells = text('h', 300);
        sc.rows.splice(0..0, vec![row; 300]);
        sc.history = vec![300];
        sc.header.history_rows = 300;
        for (limit, want) in [(None, 300), (Some(300), 300), (Some(299), 0)] {
            s.header.max_scrollback_rows = limit;
            assert_eq!(live(&s).1, want);
            assert_eq!(s.restore().unwrap().screen().pages.total_rows(), want + 4);
        }
    }

    /// A short input can't own much more memory than the base budget. It loses
    /// its oldest history, as if it had reached a scrollback limit.
    #[test]
    #[cfg(not(feature = "slow_runtime_safety"))] // Rechecks every page for each one added.
    fn tiny_history_pages_stay_within_the_budget() {
        let mut s = plain(80, 4);
        s.header.max_scrollback_bytes = None;
        s.header.max_scrollback_rows = None;
        let sc = &mut s.screens[0];
        let mut row = sc.rows[0].clone();
        row.cells = vec![];
        sc.rows.splice(0..0, vec![row; 2000]);
        sc.history = vec![1; 2000];
        sc.header.history_rows = 2000;
        let bytes = s.encode().unwrap();
        for t in [
            State::decode(&bytes).unwrap().restore().unwrap(),
            live(&s).0,
        ] {
            let size = t.screen().pages.page_size_bytes();
            assert!(size <= (256 << 20) + 64 * bytes.len(), "{size}");
            assert!(t.screen().pages.total_rows() > 500);
        }
    }

    #[test]
    fn tiny_active_pages_exceed_the_limit() {
        let mut s = plain(1, 1000);
        let sc = &mut s.screens[0];
        sc.active = vec![1; 1000];
        sc.header.page_count = 1000;
        assert!(matches!(s.restore(), Err(Error::LimitExceeded)));
        let bytes = s.encode().unwrap();
        let result = LiveDecoder::ready(&mut &bytes[..], Default::default());
        assert!(matches!(result, Err(Error::LimitExceeded)));
    }

    /// History pays for its own memory, so a long one is not cut short.
    #[test]
    fn history_pays_for_its_pages() {
        for (cols, cells, fits) in [
            (80, 0, true),
            (200, 1, true),
            (300, 6, true),
            (500, 1, true),
            (4000, 1, false),
            (4000, 500, true),
        ] {
            let mut row = plain(cols, 1).screens[0].rows[0].clone();
            row.cells = text('h', cells);
            // As many rows as one standard page holds.
            let rows = vec![row; 49_000 / (usize::from(cols) + 1)];
            let result = grid::native(&rows, cols, false, &mut grid::Budget::empty());
            assert_eq!(result.is_ok(), fits, "{cols} columns, {cells} cells");
        }
    }

    #[test]
    fn data_before_ready_is_limited_in_total() {
        let mut bytes = record::ENVELOPE.to_vec();
        for _ in 0..5 {
            record::write(&mut bytes, 3, &vec![0; 1 << 20]).unwrap();
        }
        let result = LiveDecoder::ready(&mut &bytes[..], Default::default());
        assert!(matches!(result, Err(Error::LimitExceeded)));
    }

    /// The page of a placement can be wider than the terminal.
    #[test]
    fn placements_past_the_last_column_move_to_it() {
        let mut out = Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols: 20,
                rows: 3,
                ..Default::default()
            })
            .unwrap(),
        ));
        out.feed(b"\x1b[1;15H\x1b_Ga=T,f=32,s=1,v=1,i=1,p=2;/////w==\x1b\\\x1b[H");
        let mut s = State::capture(&out.handler.terminal);
        s.header = plain(10, 3).header;
        s.screens.truncate(1);
        let t = s.restore().unwrap();
        let placements = &t.screen().kitty_images.placements;
        assert_eq!(placements.len(), 1);
        for p in placements.values() {
            let crate::kitty::Location::Pin(pin) = p.location else {
                panic!("not pinned");
            };
            // SAFETY: the page list tracks the pin and is still alive.
            assert_eq!(unsafe { (*pin).x }, 9);
        }
    }

    /// 65,535 blank columns cost three bytes, but only 80 are ever built.
    #[test]
    fn huge_blank_pages_are_cut_to_the_terminal() {
        let mut s = plain(80, 4);
        let sc = &mut s.screens[0];
        let mut row = sc.rows[0].clone();
        row.cols = u16::MAX;
        row.cells = vec![];
        sc.rows.splice(0..0, vec![row; 1000]);
        sc.history = vec![1000];
        sc.header.history_rows = 1000;
        for t in [s.restore().unwrap(), live(&s).0] {
            assert_eq!(t.screen().pages.total_rows(), 1004);
            assert!(t.screen().pages.page_size_bytes() < 2 << 20);
        }
    }

    #[test]
    fn pages_of_another_width_are_padded_or_cut() {
        let wide = |w| Cell {
            wide: w,
            ..text('\u{754c}', 1).remove(0)
        };
        let spacer = |w| Cell {
            wide: w,
            ..Default::default()
        };
        let mut s = with_history(4, 6);
        // The cut runs through a wide character.
        let mut cells = text('x', 3);
        cells.extend([wide(Wide::Wide), spacer(Wide::SpacerTail)]);
        s.screens[0].rows[0].cells = cells;
        for t in [s.restore().unwrap(), live(&s).0] {
            let rows = State::capture(&t).screens.remove(0).rows;
            assert_eq!((rows[0].cols, &rows[0].cells), (4, &text('x', 3)));
        }
        // The spacer no longer sits in the last column.
        let mut s = with_history(4, 3);
        let row = &mut s.screens[0].rows[0];
        row.cells = text('x', 2);
        row.cells.push(spacer(Wide::SpacerHead));
        row.wrap = true;
        for t in [s.restore().unwrap(), live(&s).0] {
            let rows = State::capture(&t).screens.remove(0).rows;
            assert_eq!((rows[0].cols, &rows[0].cells), (4, &text('x', 2)));
        }
        // The decoded snapshot itself keeps the widths, as 1.1.0 does.
        let bytes = s.encode().unwrap();
        assert_eq!(State::decode(&bytes).unwrap().encode().unwrap(), bytes);
    }

    /// Terminal output never makes such a cell, but a snapshot can.
    #[test]
    fn styled_background_cells_survive_a_reflow() {
        let link = crate::page::hyperlink::LinkKey::Implicit(1, b"https://example.com".to_vec());
        let mut cell = text('a', 1).remove(0);
        cell.style.flags.bold = true;
        cell.link = Some(std::sync::Arc::new(link));
        let mut s = plain(4, 2);
        for content in [
            Content::Palette(3),
            Content::Rgb(crate::color::Rgb::new(1, 2, 3)),
        ] {
            for row in &mut s.screens[0].rows {
                row.cells = vec![
                    Cell {
                        content,
                        ..cell.clone()
                    };
                    4
                ];
            }
            for cols in [2, 28] {
                let mut t = State::decode(&s.encode().unwrap())
                    .unwrap()
                    .restore()
                    .unwrap();
                t.resize(cols, 5);
                let rows = State::capture(&t).screens.remove(0).rows;
                let mut cells = rows.iter().flat_map(|r| &r.cells);
                assert!(cells.clone().count() >= 8);
                assert!(cells.all(|c| c.content == content && c.link.is_none()));
                t.resize(3, 5);
                State::capture(&t).encode().unwrap();
            }
        }
    }

    /// Background cells can have any mix of style, link and width.
    #[test]
    fn random_background_cells_survive_every_reflow() {
        let link = crate::page::hyperlink::LinkKey::Implicit(1, b"https://example.com".to_vec());
        let link = std::sync::Arc::new(link);
        for seed in 0..300u64 {
            let mut x = (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut random = move |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 11) % n
            };
            let cols = 2 + random(9) as u16;
            let mut s = plain(cols, 3);
            for row in &mut s.screens[0].rows {
                row.wrap = random(2) == 0;
                while row.cells.len() < cols.into() {
                    let mut cell = text('a', 1).remove(0);
                    if random(4) != 0 {
                        cell.content = Content::Palette(random(3) as u8);
                    }
                    cell.style.flags.bold = random(3) == 0;
                    cell.link = (random(3) == 0).then(|| link.clone());
                    let left = usize::from(cols) - row.cells.len();
                    if left > 1 && random(3) == 0 {
                        let mut tail = cell.clone();
                        cell.wide = Wide::Wide;
                        tail.wide = Wide::SpacerTail;
                        if random(2) == 0 {
                            tail.content = Content::Codepoint('\0');
                        }
                        row.cells.extend([cell, tail]);
                    } else {
                        if left == 1 && row.wrap && random(2) == 0 {
                            cell.wide = Wide::SpacerHead;
                        }
                        row.cells.push(cell);
                    }
                }
            }
            let s = State::decode(&s.encode().unwrap()).unwrap();
            let mut t = s.restore().unwrap();
            for _ in 0..4 {
                t.resize(1 + random(20) as u16, 3 + random(3) as u16);
                let bytes = State::capture(&t).encode().unwrap();
                State::decode(&bytes).unwrap().restore().unwrap();
                let _ = t.screen().clone(crate::point::Point::screen(0, 0), None);
            }
        }
    }

    #[test]
    fn active_pages_of_another_width_are_restored() {
        for width in [2, 9] {
            let mut s = plain(5, 3);
            for r in &mut s.screens[0].rows {
                r.cols = width;
                r.cells = text('a', 2);
            }
            let t = State::decode(&s.encode().unwrap()).unwrap();
            let mut out = Stream::new(TerminalHandler::new(t.restore().unwrap()));
            assert_active_width(&out.handler.terminal);
            out.feed(b"\x1b[3;5HZ\x1b[1;5HY");
            let rows = State::capture(&out.handler.terminal).screens.remove(0).rows;
            assert_eq!(rows[1].cells, text('a', 2));
            assert_eq!(rows[0].cells[4], text('Y', 1)[0]);
        }
    }

    /// Restore pages of random widths, then use everything that reads rows.
    #[test]
    fn every_reader_works_after_a_restore_of_mixed_widths() {
        for seed in 0..if cfg!(feature = "slow_runtime_safety") {
            60
        } else {
            400
        } {
            let mut x = (seed + 1u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut random = move |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 11) % n
            };
            let (cols, rows) = (1 + random(30) as u16, 1 + random(8) as u16);
            let mut s = plain(cols, rows);
            let sc = &mut s.screens[0];
            let blank = sc.rows[0].clone();
            let width = 1 + random(45) as u16;
            for r in &mut sc.rows {
                r.cols = width;
                r.cells = text('a', random(u64::from(width) + 1) as usize);
            }
            for _ in 0..1 + random(4) {
                let (width, n) = (1 + random(45) as u16, 1 + random(5) as u16);
                for _ in 0..n {
                    let mut row = blank.clone();
                    row.cols = width;
                    row.wrap = random(3) == 0;
                    row.cells = text('n', random(u64::from(width) + 1) as usize);
                    sc.rows.insert(0, row);
                }
                sc.history.push(n);
                sc.header.history_rows += u64::from(n);
            }
            let s = State::decode(&s.encode().unwrap()).unwrap();
            let t = if random(2) == 0 {
                s.restore().unwrap()
            } else {
                live(&s).0
            };
            let mut out = Stream::new(TerminalHandler::new(t));
            for _ in 0..8 {
                read_everything(&mut out.handler.terminal);
                match random(6) {
                    0 | 1 => {
                        let (c, r) = (1 + random(40) as u16, 1 + random(12) as u16);
                        out.handler.terminal.resize(c, r);
                    }
                    2 => out.feed(b"\x1b[?7l"),
                    3 => out.feed(b"\x1b[?7h"),
                    4 => out.feed("\x1b[1;999HZ\x1b[999;999Hxy\u{754c}ab\r\n\n\n".as_bytes()),
                    _ => out.feed(b"\x1b[H\x1bM\x1b[2J\x1b[999;1Hq\x1b[1@\x1b[2P"),
                }
                assert_active_width(&out.handler.terminal);
            }
        }
    }

    fn read_everything(t: &mut Terminal) {
        use crate::point::{Point, Tag};
        use crate::screen::{Scroll, selection::Selection};
        let mut render = crate::render::RenderState::new();
        for scroll in [Scroll::Top, Scroll::Active] {
            t.screen_mut().scroll(scroll);
            render.update(t);
            let _ = t.snapshot_window(3);
            let _ = t.snapshot_window_tracking(3);
        }
        let cols = usize::from(t.cols);
        assert!(t.snapshot().all_rows.iter().all(|r| r.cells.len() == cols));
        let _ = t.screen().dump_string(Tag::Screen, true);
        let _ = State::capture(t).encode().unwrap();
        let options = crate::formatter::Options::vt();
        let mut text = crate::formatter::Output::new();
        crate::formatter::TerminalFormatter::new(t, &options).format(&mut text);
        let (last_x, last_y) = (t.cols - 1, t.screen().pages.total_rows() as u32 - 1);
        // The top of a longer clone would be history, where 1.1.0 leaves the cursor.
        let bottom = Point::screen(0, u32::from(t.rows) - 1);
        let mut copy = t.screen().clone(Point::screen(0, 0), Some(bottom));
        copy.cursor_absolute(last_x, 0);
        copy.test_write_string("z");
        let pages = &t.screen().pages;
        let first = pages.pin(Point::screen(0, 0)).unwrap();
        let last = pages.pin(Point::screen(last_x, last_y)).unwrap();
        for rectangle in [false, true] {
            let selection = Selection::init(first, last, rectangle);
            let _ = t.screen().selection_string(&selection, true);
        }
        if let Some(all) = t.screen().select_all() {
            t.screen_mut().select(Some(all));
            let _ = t.screen().selection_string(&all, false);
        }
        crate::search::ScreenSearch::new(t.screen_mut(), b"n").search_all(t.screen_mut());
    }

    /// Every cell must be counted after rows are packed into other pages.
    #[test]
    #[cfg(not(feature = "slow_runtime_safety"))] // Rechecks 90,000 cells per write.
    fn resized_large_pages_do_not_overflow_reference_counts() {
        let mut s = plain(300, 300);
        for r in &mut s.screens[0].rows {
            r.cells = text('a', 300);
            for c in &mut r.cells {
                c.style.flags.bold = true;
            }
        }
        s.screens[0].active = vec![300];
        s.screens[0].header.page_count = 1;
        for (cols, wrap) in [(150, "h"), (310, "h"), (310, "l"), (7, "h")] {
            let mut out = Stream::new(TerminalHandler::new(s.restore().unwrap()));
            out.feed(format!("\x1b[?7{wrap}").as_bytes());
            out.handler.terminal.resize(cols, 300);
            let pages = &out.handler.terminal.screen().pages;
            let mut node = pages.first_node();
            while !node.is_null() {
                // SAFETY: the list is not changed while its nodes are walked.
                let page = unsafe { &(*node).data };
                assert!(usize::from(page.size.rows) * usize::from(page.size.cols) < 65_535);
                node = unsafe { (*node).next };
            }
        }
    }

    /// Damaged input that only this decoder accepted. libghostty-vt 1.1.0
    /// rejects it because the cursor's page has room for one style.
    #[test]
    fn damaged_reference_sample_is_rejected() {
        let bytes = fixture(include_str!("testdata/damaged-cursor-style.hex"));
        assert_eq!(
            State::decode(&bytes),
            Err(Error::Invalid("cursor style capacity"))
        );
        assert!(LiveDecoder::ready(&mut &bytes[..], Default::default()).is_err());
    }

    #[test]
    fn restored_pages_have_room_and_count_like_pool_pages() {
        let mut t = plain(80, 4).restore().unwrap();
        let size = t.screen().pages.page_size_bytes();
        assert_eq!(size, crate::page::size_of_std_page());
        for _ in 0..50 {
            t.index();
        }
        assert_eq!(t.screen().pages.total_pages(), 1);
        assert_eq!(t.screen().pages.page_size_bytes(), size);
    }

    #[test]
    fn capture_does_not_change_page_memory() {
        let t = with_history(20, 5).restore().unwrap();
        let before = t.screen().pages.page_size_bytes();
        let _ = State::capture(&t).encode().unwrap();
        assert_eq!(t.screen().pages.page_size_bytes(), before);
    }

    #[test]
    fn history_is_compressed_on_request_and_capture_leaves_it_so() {
        if !crate::compress::can_reclaim() {
            return;
        }
        let mut s = plain(80, 4);
        let sc = &mut s.screens[0];
        let mut row = sc.rows[0].clone();
        row.cells = text('h', 70);
        sc.rows.splice(0..0, vec![row; 600]);
        sc.history = vec![300, 300];
        sc.header.history_rows = 600;
        let bytes = s.encode().unwrap();
        for compress_history in [false, true] {
            let mut input = &bytes[..];
            let options = DecodeOptions {
                compress_history,
                ..Default::default()
            };
            let (mut d, mut t, _) = LiveDecoder::ready(&mut input, options).unwrap();
            while d.advance(&mut input, &mut t).unwrap().is_some() {}
            let want = if compress_history { 2 } else { 0 };
            let pages = |t: &Terminal| t.screen().pages.memory_usage().compressed_pages;
            assert_eq!(pages(&t), want);
            let copy = State::capture(&t);
            assert_eq!(State::decode(&copy.encode().unwrap()).unwrap(), s);
            assert_eq!(pages(&t), want);
        }
    }

    /// Saving a terminal must not change which pages are compressed, now or
    /// after more scrolling and compression.
    #[test]
    fn encoding_does_not_change_later_compression() {
        use crate::compress::CompressionMode;
        if !crate::compress::can_reclaim() {
            return;
        }
        let usage = |save: bool| {
            let mut out = Stream::new(TerminalHandler::new(plain(80, 24).restore().unwrap()));
            for i in 0..3000 {
                out.feed(format!("line {i}\r\n").as_bytes());
            }
            let t = &mut out.handler.terminal;
            t.compress(CompressionMode::Full);
            let mut seen = Vec::new();
            for delta in [0, -864, 400, -2000] {
                t.screen_mut()
                    .scroll(crate::screen::Scroll::DeltaRow(delta));
                if save {
                    State::capture(t).encode().unwrap();
                }
                seen.push(t.screen().pages.memory_usage());
                t.compress(CompressionMode::Full);
                seen.push(t.screen().pages.memory_usage());
            }
            seen
        };
        let want = usage(false);
        assert!(want[0].compressed_pages > 1);
        assert_eq!(usage(true), want);
    }

    fn assert_counts(t: &Terminal) {
        for screen in KEYS.iter().filter_map(|&key| t.screens.get(key)) {
            let k = &screen.kitty_images;
            for (id, image) in &k.images {
                let n = k.placements.keys().filter(|p| p.image_id == *id).count();
                assert_eq!(image.placement_count as usize, n);
            }
        }
    }

    #[test]
    fn placements_are_counted() {
        for f in [
            include_str!("testdata/kitty-animation-v1.hex"),
            include_str!("testdata/kitty-relative-v1.hex"),
            include_str!("testdata/kitty-history-v1.hex"),
        ] {
            let state = State::decode(&fixture(f)).unwrap();
            for t in [state.restore().unwrap(), live(&state).0] {
                assert_counts(&t);
                // Delete visible placements, then all of image 1 and every
                // image in the ID range.
                let mut s = Stream::new(TerminalHandler::new(t));
                for delete in ["d=A", "d=I,i=1", "d=R,x=1,y=4294967295"] {
                    s.feed(format!("\x1b_Ga=d,{delete}\x1b\\").as_bytes());
                    assert_counts(&s.handler.terminal);
                }
                assert!(s.handler.terminal.screen().kitty_images.images.is_empty());
            }
        }
    }

    #[test]
    fn live_history_marks_prompts_seen() {
        let mut s = with_history(20, 20);
        s.screens[0].rows[0].semantic_prompt = crate::page::SemanticPrompt::Prompt;
        assert!(s.restore().unwrap().screen().semantic_prompt.seen);
        assert!(live(&s).0.screen().semantic_prompt.seen);
    }

    #[test]
    fn partial_frame_upload_resumes_by_id_or_number() {
        for name in ["i=7", "I=9"] {
            let mut a = Stream::new(TerminalHandler::new(
                Terminal::new(Options {
                    cols: 10,
                    rows: 4,
                    ..Default::default()
                })
                .unwrap(),
            ));
            a.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,{name};/////w==\x1b\\").as_bytes());
            a.feed(format!("\x1b_Ga=f,f=32,s=1,v=1,{name},m=1;////\x1b\\").as_bytes());
            let bytes = State::capture_stream(&a).unwrap().encode().unwrap();
            let mut b = State::decode(&bytes).unwrap().resume(1024).unwrap();
            a.handler.take_output();
            for s in [&mut a, &mut b] {
                s.feed(b"\x1b_Ga=f,m=0;/w==\x1b\\");
            }
            let want = a.handler.take_output();
            assert!(String::from_utf8_lossy(&want).contains("OK"));
            assert_eq!(b.handler.take_output(), want);
        }
    }

    /// Advancing an animation changes its image's generation, but pixels that
    /// arrive afterwards still belong to it and must wake idle playback.
    #[test]
    fn late_pixels_reach_an_image_whose_content_changed() {
        let state =
            State::decode(&fixture(include_str!("testdata/kitty-animation-v1.hex"))).unwrap();
        let bytes = state.encode().unwrap();
        let mut input = &bytes[..];
        let (mut d, mut t, _) = LiveDecoder::ready(&mut input, Default::default()).unwrap();
        for key in KEYS {
            let Some(s) = t.screens.get_mut(key) else {
                continue;
            };
            let k = &mut s.kitty_images;
            k.mark_mutated();
            let generation = k.generation;
            for image in k.images.values_mut() {
                image.generation = generation;
                if let Some(a) = &mut image.animation {
                    a.state = Playback::Running;
                }
            }
            assert_eq!(k.animation_tick(0), None);
        }
        let mut images = 0;
        while let Some(p) = d.advance(&mut input, &mut t).unwrap() {
            if let LiveProgress::Image { bytes, .. } = p {
                assert_ne!(bytes, 0);
                images += 1;
            }
        }
        assert!(images > 1);
        assert!(KEYS.iter().any(|&key| {
            t.screens
                .get_mut(key)
                .is_some_and(|s| s.kitty_images.animation_tick(0).is_some())
        }));
    }

    #[test]
    fn declared_frame_sizes_do_not_overflow() {
        // A gray 2^31 x 2^30 image with two full RGBA frames.
        let mut p: Vec<u8> = vec![0, 0];
        for v in [1u32, 1, 1, 0] {
            p.extend(v.to_le_bytes());
        }
        p.push(0);
        for v in [1u32, 0, 1 << 31, 1 << 30] {
            p.extend(v.to_le_bytes());
        }
        p.extend([4, 0]);
        p.extend((1u64 << 61).to_le_bytes());
        p.extend([1, 2]);
        for v in [0u32, 0, 0, 1, 2] {
            p.extend(v.to_le_bytes());
        }
        for _ in 0..2 {
            p.extend(1u32.to_le_bytes());
            p.extend((1u64 << 63).to_le_bytes());
        }
        let b = plain(4, 2).encode().unwrap();
        let mut i = &b[10..];
        let mut out = record::ENVELOPE.to_vec();
        while !i.is_empty() {
            let (tag, payload) = record::read(&mut i).unwrap();
            if tag == 7 {
                record::write(&mut out, 8, &p).unwrap();
            }
            record::write(&mut out, tag, payload).unwrap();
        }
        let s = State::decode(&out).unwrap();
        assert!(s.screens[0].graphics.state().is_some());
        assert!(s.restore().unwrap().screen().kitty_images.images.is_empty());
    }
}
