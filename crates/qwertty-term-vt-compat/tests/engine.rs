//! The parts of the libghostty-rs API that this crate implements, on the qwertty-term engine.

use std::cell::RefCell;
use std::rc::Rc;

use qwertty_term_vt_compat::color::{PaletteIndex, Rgb};
use qwertty_term_vt_compat::effect::{
    ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnColorScheme,
    OnDeviceAttributes, OnProgramStatus, OnPtyWrite, OnSize, OnTitleChanged, OnXtversion,
    PrimaryDeviceAttributes, ProgramStatus, SecondaryDeviceAttributes, TertiaryDeviceAttributes,
};
use qwertty_term_vt_compat::mode::Mode;
use qwertty_term_vt_compat::point::{Coordinate, Point, Space};
use qwertty_term_vt_compat::report::{ColorScheme, SizeReportSize};
use qwertty_term_vt_compat::search::{MatchBuffer, Search};
use qwertty_term_vt_compat::selection::gesture::{DragEvent, Geometry, Gesture, PressEvent};
use qwertty_term_vt_compat::terminal::ScrollViewport;
use qwertty_term_vt_compat::{Error, Terminal, ffi, key, mouse, style};

#[test]
fn writes_move_the_cursor_and_set_the_pen() -> Result<(), Error> {
    let mut terminal = Terminal::new(10, 4)?;
    terminal.vt_write(b"one\r\ntwo\x1b[1;38;5;9m\x1b]2;build\x07\x1b[?25l");
    assert_eq!((terminal.cursor_x()?, terminal.cursor_y()?), (3, 1));
    let pen = terminal.cursor_visual_style()?;
    assert!(pen.bold);
    assert_eq!(pen.fg_color, style::StyleColor::Palette(PaletteIndex(9)));
    assert_eq!(terminal.title()?, b"build");
    assert!(!terminal.mode(Mode::CURSOR_VISIBLE)?);
    Ok(())
}

#[test]
fn scrollback_is_counted_and_scrolled() -> Result<(), Error> {
    let mut terminal = Terminal::new(10, 2)?;
    terminal.vt_write(b"1\r\n2\r\n3\r\n4\r\n5");
    assert_eq!(
        (terminal.total_rows()?, terminal.scrollback_rows()?),
        (5, 3)
    );
    terminal.scroll_viewport(ScrollViewport::Delta(-2))?;
    let bar = terminal.scrollbar()?;
    assert_eq!((bar.total, bar.offset, bar.len), (5, 1, 2));
    Ok(())
}

#[test]
fn resize_reflows_and_rejects_zero() -> Result<(), Error> {
    let mut terminal = Terminal::new(4, 3)?;
    terminal.vt_write(b"abcdef");
    terminal.resize(8, 3, 9, 18)?;
    assert_eq!((terminal.cols()?, terminal.cursor_y()?), (8, 0));
    assert_eq!(terminal.width_px()?, 72);
    assert!(matches!(
        terminal.resize(0, 3, 9, 18),
        Err(Error::InvalidValue)
    ));
    assert!(Terminal::new(0, 3).is_err());
    Ok(())
}

#[test]
fn program_colors_override_the_defaults() -> Result<(), Error> {
    let (red, blue) = (Rgb { r: 255, g: 0, b: 0 }, Rgb { r: 0, g: 0, b: 255 });
    let mut terminal = Terminal::new(10, 2)?;
    assert_eq!(terminal.fg_color()?, (None));
    terminal.set_default_fg_color(Some(red))?;
    assert_eq!(terminal.fg_color()?, (Some(red)));
    terminal.vt_write(b"\x1b]10;#0000ff\x07");
    assert_eq!(terminal.fg_color()?, (Some(blue)));
    assert_eq!(terminal.default_fg_color()?, (Some(red)));
    Ok(())
}

#[test]
fn key_encoder_follows_the_terminal() -> Result<(), Error> {
    let mut event = key::Event::new()?;
    event
        .set_action(key::Action::Press)
        .set_key(key::Key::ArrowUp);
    let mut encoder = key::Encoder::new()?;
    let mut terminal = Terminal::new(10, 2)?;
    let mut encode = |terminal: &Terminal<'_>| {
        let mut bytes = Vec::new();
        encoder.set_options_from_terminal(terminal);
        encoder.encode_to_vec(&event, &mut bytes)?;
        Ok::<_, Error>(bytes)
    };
    assert_eq!(encode(&terminal)?, b"\x1b[A");
    terminal.vt_write(b"\x1b[?1h");
    assert_eq!(encode(&terminal)?, b"\x1bOA");
    Ok(())
}

#[test]
fn mouse_encoder_reports_in_the_requested_format() -> Result<(), Error> {
    let mut terminal = Terminal::new(10, 5)?;
    terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
    let mut encoder = mouse::Encoder::new()?;
    encoder
        .set_options_from_terminal(&terminal)
        .set_size(mouse::EncoderSize {
            screen_width: 100,
            screen_height: 100,
            cell_width: 10,
            cell_height: 20,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        })?;
    let mut event = mouse::Event::new()?;
    event
        .set_action(mouse::Action::Press)
        .set_button(Some(mouse::Button::Left))
        .set_position(mouse::Position { x: 25.0, y: 45.0 });
    let mut bytes = Vec::new();
    encoder.encode_to_vec(&event, &mut bytes)?;
    assert_eq!(bytes, b"\x1b[<0;3;3M");
    Ok(())
}

/// What the callbacks saw, in order.
#[derive(Clone, Default)]
struct Seen(Rc<RefCell<Vec<Vec<u8>>>>);

impl OnPtyWrite for Seen {
    fn on_pty_write<'t>(&mut self, _terminal: &'t Terminal<'_>, data: &'t [u8]) {
        self.0.borrow_mut().push(data.to_vec());
    }
}

impl OnTitleChanged for Seen {
    fn on_title_changed(&mut self, terminal: &Terminal<'_>) {
        // The terminal is readable while it is being written to.
        let title = terminal.title().expect("the title is set").to_vec();
        self.0.borrow_mut().push(title);
    }
}

#[test]
fn callbacks_run_during_the_write_that_causes_them() -> Result<(), Error> {
    let seen = Seen::default();
    let mut terminal = Terminal::new(10, 4)?;
    // Without a callback the reply is dropped, and must not turn up later.
    terminal.vt_write(b"\x1b[6n");
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?
        .with_on_title_changed()?;
    terminal.vt_write(b"ab\x1b[6n\x1b]2;build\x07\x1b[6n");
    let expected: [&[u8]; 3] = [b"\x1b[1;3R", b"build", b"\x1b[1;3R"];
    assert_eq!(*seen.0.borrow(), expected);
    Ok(())
}

#[test]
fn utf8_mouse_reports_skip_cells_that_are_not_codepoints() -> Result<(), Error> {
    let mut terminal = Terminal::new(10, 5)?;
    terminal.vt_write(b"\x1b[?1000h\x1b[?1005h");
    let mut encoder = mouse::Encoder::new()?;
    encoder
        .set_options_from_terminal(&terminal)
        .set_size(mouse::EncoderSize {
            screen_width: 70_000,
            screen_height: 100,
            cell_width: 1,
            cell_height: 1,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        })?;
    let mut event = mouse::Event::new()?;
    event
        .set_action(mouse::Action::Press)
        .set_button(Some(mouse::Button::Left))
        .set_position(mouse::Position {
            x: 55_300.0,
            y: 0.0,
        });
    let mut bytes = Vec::new();
    encoder.encode_to_vec(&event, &mut bytes)?;
    assert!(bytes.is_empty());
    Ok(())
}

impl OnSize for Seen {
    fn on_size(&mut self, _terminal: &Terminal<'_>) -> Option<SizeReportSize> {
        Some(SizeReportSize {
            rows: 5,
            columns: 20,
            cell_width: 8,
            cell_height: 16,
        })
    }
}

impl OnColorScheme for Seen {
    fn on_color_scheme(&mut self, _terminal: &Terminal<'_>) -> Option<ColorScheme> {
        Some(ColorScheme::Dark)
    }
}

impl OnXtversion for Seen {
    fn on_xtversion<'t>(&mut self, _terminal: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(b"embedder 1")
    }
}

impl OnDeviceAttributes for Seen {
    fn on_device_attributes(&mut self, _terminal: &Terminal<'_>) -> Option<DeviceAttributes> {
        Some(DeviceAttributes {
            primary: PrimaryDeviceAttributes::new(
                ConformanceLevel::VT220,
                &[
                    DeviceAttributeFeature::ANSI_COLOR,
                    DeviceAttributeFeature::CLIPBOARD,
                ],
            ),
            secondary: SecondaryDeviceAttributes {
                device_type: DeviceType::VT220,
                firmware_version: 10,
                rom_cartridge: 0,
            },
            tertiary: TertiaryDeviceAttributes::default(),
        })
    }
}

impl OnProgramStatus for Seen {
    fn on_program_status<'t>(&mut self, _terminal: &'t Terminal<'_>, report: ProgramStatus<'t>) {
        let mut line = report.id().to_vec();
        line.push(b' ');
        line.extend_from_slice(report.message());
        self.0.borrow_mut().push(line);
    }
}

/// Writes `sequence` to a terminal and returns what each callback saw.
fn replies(terminal: &mut Terminal<'_>, seen: &Seen, sequence: &str) -> Vec<String> {
    terminal.vt_write(sequence.as_bytes());
    let seen = std::mem::take(&mut *seen.0.borrow_mut());
    seen.into_iter()
        .map(|bytes| String::from_utf8(bytes).expect("replies are text"))
        .collect()
}

#[test]
fn callbacks_answer_queries_and_defaults_apply_without_them() -> Result<(), Error> {
    let cases = [
        // Sequence, reply without callbacks, reply with them.
        ("\x1b[c", Some("\x1b[?62;22c"), "\x1b[?62;22;52c"),
        ("\x1b[>c", Some("\x1b[>1;0;0c"), "\x1b[>1;10;0c"),
        (
            "\x1b[>q",
            Some("\x1bP>|libghostty\x1b\\"),
            "\x1bP>|embedder 1\x1b\\",
        ),
        ("\x1b[?996n", None, "\x1b[?997;1n"),
        ("\x1b[14t", None, "\x1b[4;80;160t"),
        ("\x1b[18t", None, "\x1b[8;5;20t"),
    ];
    let seen = Seen::default();
    let mut plain = Terminal::new(20, 5)?;
    plain.register_effects(seen.clone())?.with_on_pty_write()?;
    for (sequence, expected, _) in cases {
        let expected: Vec<_> = expected.into_iter().collect();
        assert_eq!(
            replies(&mut plain, &seen, sequence),
            expected,
            "{sequence:?}"
        );
    }
    let mut answering = Terminal::new(20, 5)?;
    answering
        .register_effects(seen.clone())?
        .with_on_pty_write()?
        .with_on_size()?
        .with_on_color_scheme()?
        .with_on_device_attributes()?
        .with_on_xtversion()?;
    for (sequence, _, expected) in cases {
        assert_eq!(
            replies(&mut answering, &seen, sequence),
            [expected],
            "{sequence:?}"
        );
    }
    Ok(())
}

#[test]
fn titles_are_not_reported_unless_enabled() -> Result<(), Error> {
    let seen = Seen::default();
    let mut terminal = Terminal::new(20, 5)?;
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?;
    // A program could otherwise make the terminal type text it chose.
    assert!(replies(&mut terminal, &seen, "\x1b]2;build\x07\x1b[21t").is_empty());
    Ok(())
}

#[test]
fn resizing_reports_the_size_to_programs_that_asked() -> Result<(), Error> {
    let seen = Seen::default();
    let mut terminal = Terminal::new(20, 5)?;
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?;
    terminal.resize(30, 6, 8, 16)?;
    assert!(replies(&mut terminal, &seen, "").is_empty());
    replies(&mut terminal, &seen, "\x1b[?2048h");
    terminal.resize(40, 7, 8, 16)?;
    assert_eq!(replies(&mut terminal, &seen, ""), ["\x1b[48;7;40;112;320t"]);
    Ok(())
}

#[test]
fn program_status_is_supported_only_with_a_callback() -> Result<(), Error> {
    let seen = Seen::default();
    let mut terminal = Terminal::new(20, 5)?;
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?;
    let query = "\x1b]7501;?\x1b\\";
    assert!(replies(&mut terminal, &seen, query).is_empty());
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?
        .with_on_program_status()?;
    assert_eq!(replies(&mut terminal, &seen, query).len(), 1);
    let report = "\x1b]7501;state=working:id=build:msg=QnVpbGRpbmc=\x1b\\";
    assert_eq!(replies(&mut terminal, &seen, report), ["build Building"]);
    Ok(())
}

#[test]
fn apc_limits_apply_to_kitty_images_and_can_be_restored() -> Result<(), Error> {
    let image = "\x1b_Ga=t,f=24,s=1,v=1,i=1;AAAA\x1b\\";
    let seen = Seen::default();
    let mut terminal = Terminal::new(20, 5)?;
    terminal
        .register_effects(seen.clone())?
        .with_on_pty_write()?;
    let accepted = replies(&mut terminal, &seen, image);
    assert_eq!(accepted, ["\x1b_Gi=1;OK\x1b\\"]);
    terminal.set_kitty_apc_max_bytes(Some(1))?;
    assert_ne!(replies(&mut terminal, &seen, image), accepted);
    terminal.set_kitty_apc_max_bytes(None)?;
    assert_eq!(replies(&mut terminal, &seen, image), accepted);
    Ok(())
}

fn terminal_with(text: &str) -> Result<Terminal<'static>, Error> {
    let mut terminal = Terminal::new(20, 4)?;
    terminal.vt_write(text.as_bytes());
    Ok(terminal)
}

fn at(x: u16, y: u32) -> Point {
    Point::Active(Coordinate { x, y })
}

#[test]
fn matches_read_after_a_reset_are_never_on_freed_pages() -> Result<(), Error> {
    for viewport in [false, true] {
        let mut terminal = terminal_with("hello")?;
        let mut search = Search::new(&terminal)?;
        search.set_needle(&mut terminal, b"hello")?;
        search.run(&terminal)?;
        let mut buffer = MatchBuffer::new();
        let mut count = |terminal: &Terminal<'_>| -> Result<usize, Error> {
            Ok(match viewport {
                false => search.matches(terminal, &mut buffer)?.count(),
                true => search.viewport_matches(terminal, &mut buffer)?.count(),
            })
        };
        assert_eq!(count(&terminal)?, 1);
        terminal.reset();
        assert_eq!(count(&terminal)?, 0);
    }
    Ok(())
}

#[test]
fn matches_across_pages_follow_pruned_scrollback() -> Result<(), Error> {
    let needle = b"abcdefghijklmnopqrstuvwxyz0123456";
    let (cols, rows, top) = (500, 900, 600);
    let mut terminal = Terminal::new(cols, 4)?;
    terminal.set_scrollback_max_bytes(Some(200_000_000))?;
    let line: Vec<u8> = needle.iter().copied().cycle().take(500 * rows).collect();
    for spare in [0, 10, 25, 50, 100] {
        terminal.reset();
        terminal.set_scrollback_max_lines(None)?;
        terminal.vt_write(&line);
        terminal.scroll_viewport(ScrollViewport::Row(top))?;
        let mut search = Search::new(&terminal)?;
        search.set_needle(&mut terminal, needle)?;
        search.run(&terminal)?;
        let mut buffer = MatchBuffer::new();
        assert!(search.viewport_matches(&terminal, &mut buffer)?.count() > 0);
        let keep = terminal.scrollback_rows()? - top + spare;
        terminal.set_scrollback_max_lines(Some(keep))?;
        search.run(&terminal)?;
        for found in search.viewport_matches(&terminal, &mut buffer)? {
            assert!(
                terminal
                    .point_from_grid_ref(found.start(), Space::Screen)?
                    .is_some()
            );
        }
    }
    Ok(())
}

#[test]
fn a_gesture_starts_over_on_another_terminal() -> Result<(), Error> {
    let geometry = Geometry {
        columns: 20,
        cell_width: 10,
        padding_left: 0,
        screen_height: 80,
    };
    for drop_first in [false, true] {
        let mut gesture = Gesture::new()?;
        let mut first = Some(terminal_with("hello")?);
        if let Some(first) = &first {
            PressEvent::new()?.apply(&mut gesture, first, first.grid_ref(at(1, 0))?)?;
            assert!(gesture.query(first).anchor()?.is_some());
        }
        if drop_first {
            first = None;
        }
        let second = terminal_with("hello")?;
        assert!(gesture.query(&second).anchor()?.is_none());
        let to = second.grid_ref(at(4, 0))?;
        let dragged = DragEvent::new()?.apply(&mut gesture, &second, to, geometry)?;
        assert!(dragged.is_none());
        PressEvent::new()?.apply(&mut gesture, &second, second.grid_ref(at(2, 0))?)?;
        assert!(gesture.query(&second).anchor()?.is_some());
        if let Some(first) = &first {
            assert!(gesture.query(first).anchor()?.is_none());
        }
        // The gesture may also outlive the terminal it is on.
        drop(second);
        drop(gesture);
    }
    Ok(())
}

#[test]
fn references_to_another_terminal_are_not_kept() -> Result<(), Error> {
    let terminal = terminal_with("hello")?;
    let other = terminal_with("hello")?;
    let mut gesture = Gesture::new()?;
    let pressed = PressEvent::new()?.apply(&mut gesture, &terminal, other.grid_ref(at(1, 0))?);
    assert!(matches!(pressed, Err(Error::InvalidValue)));
    let selection = other.select(other.grid_ref(at(0, 0))?, other.grid_ref(at(3, 0))?, false);
    let selected = terminal.set_selection(Some(selection)).map(|_| ());
    assert!(matches!(selected, Err(Error::InvalidValue)));
    assert!(terminal.selection()?.is_none());
    Ok(())
}

#[test]
fn selection_options_keep_their_codepoints() -> Result<(), Error> {
    let terminal = terminal_with("xxhelloxx")?;
    let from = || terminal.grid_ref(at(3, 0));
    let codepoints = |c: char| -> Vec<char> { std::iter::repeat_n(c, 40).collect() };
    let line = terminal
        .select_line(from()?)
        .with_whitespace(&codepoints('x'));
    let word = terminal
        .select_word(from()?)
        .with_boundary_codepoints(&codepoints('x'));
    let between = terminal
        .select_word_between(from()?, from()?)
        .with_boundary_codepoints(&codepoints('x'));
    // Likely to land where the slices above were.
    let reused = codepoints('h');
    for found in [line.finish()?, word.finish()?, between.finish()?] {
        let found = found.expect("a selection");
        let ends = [found.start(), found.end()]
            .map(|end| terminal.point_from_grid_ref(end, Space::Active));
        let [start, end] = ends.map(|p| p.ok().flatten().map(|p| p.x));
        assert_eq!((start, end), (Some(2), Some(6)));
    }
    drop(reused);
    Ok(())
}

#[test]
fn parser_limits_cannot_change_during_a_write() {
    use ffi::TerminalOption as O;
    unsafe extern "C" fn bell(terminal: ffi::Terminal, results: *mut core::ffi::c_void) {
        let max = 64_usize;
        for option in [
            O::UNKNOWN_MAX_BYTES,
            O::APC_MAX_BYTES,
            O::APC_MAX_BYTES_KITTY,
        ] {
            // SAFETY: The options take a `usize`, and `results` is the vector below.
            unsafe {
                let result = ffi::ghostty_terminal_set(terminal, option, (&raw const max).cast());
                (*results.cast::<Vec<ffi::Result::Type>>()).push(result);
            }
        }
    }
    let mut results: Vec<ffi::Result::Type> = Vec::new();
    // SAFETY: The terminal is freed last, and each option gets the type it takes.
    unsafe {
        let mut terminal = core::ptr::null_mut();
        ffi::ghostty_terminal_new(core::ptr::null(), &raw mut terminal, 8, 3);
        ffi::ghostty_terminal_set(terminal, O::USERDATA, (&raw mut results).cast());
        ffi::ghostty_terminal_set(terminal, O::BELL, bell as *const core::ffi::c_void);
        ffi::ghostty_terminal_vt_write(terminal, b"\x07".as_ptr(), 1);
        ffi::ghostty_terminal_free(terminal);
    }
    assert_eq!(results, [ffi::Result::INVALID_VALUE; 3]);
}
