//! The parts of the libghostty-rs API that this crate implements, on the qwertty-term engine.

use libghostty_vt::color::{PaletteIndex, Rgb};
use libghostty_vt::mode::Mode;
use libghostty_vt::terminal::ScrollViewport;
use libghostty_vt::{Error, Terminal, key, mouse, style};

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
