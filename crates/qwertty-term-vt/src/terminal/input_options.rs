//! What the program asked for about keys and mouse events, for the encoders in
//! [`qwertty_term_input`].
//!
//! Port of `Options.fromTerminal` in `key_encode.zig` and `mouse_encode.zig`.

use qwertty_term_input::{key_encode, mouse_encode};

use super::Terminal;
use crate::modes::Mode;

impl Terminal {
    /// How to encode keys for the program right now.
    ///
    /// Programs change this at any time, so ask again for every key. The terminal doesn't know
    /// `macos_option_as_alt`, which is up to the user. Set it on the result if you need it.
    ///
    /// ```
    /// use qwertty_term_input::key::{Key, KeyEvent};
    /// use qwertty_term_input::key_encode;
    /// use qwertty_term_vt::stream::{Stream, TerminalHandler};
    /// use qwertty_term_vt::terminal::{Options, Terminal};
    ///
    /// let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
    /// let mut stream = Stream::new(TerminalHandler::new(terminal));
    /// let up = KeyEvent { key: Key::ArrowUp, ..Default::default() };
    /// let encode = |t: &Terminal| key_encode::encode(&up, &t.key_encode_options());
    /// assert_eq!(encode(stream.terminal()), b"\x1b[A");
    /// stream.feed(b"\x1b[?1h");
    /// assert_eq!(encode(stream.terminal()), b"\x1bOA");
    /// ```
    pub fn key_encode_options(&self) -> key_encode::Options {
        key_encode::Options {
            cursor_key_application: self.modes.get(Mode::CursorKeys),
            keypad_key_application: self.modes.get(Mode::KeypadKeys),
            backarrow_key_mode: self.modes.get(Mode::BackarrowKeyMode),
            ignore_keypad_with_numlock: self.modes.get(Mode::IgnoreKeypadWithNumlock),
            alt_esc_prefix: self.modes.get(Mode::AltEscPrefix),
            modify_other_keys_state_2: self.flags.modify_other_keys_2,
            kitty_flags: key_encode::KittyFlags::from_bits(
                self.screen().kitty_keyboard.current().int(),
            ),
            ..Default::default()
        }
    }

    /// How to encode mouse events for the program right now. Ask again for every event.
    ///
    /// `size` is the size in pixels of what is on the screen, and `any_button_pressed` includes the
    /// event itself.
    pub fn mouse_encode_options(
        &self,
        size: mouse_encode::Size,
        any_button_pressed: bool,
    ) -> mouse_encode::Options {
        mouse_encode::Options {
            event: self.flags.mouse_event,
            format: self.flags.mouse_format,
            size,
            any_button_pressed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{Stream, TerminalHandler};
    use crate::terminal::{MouseEvent, MouseFormat, Options};

    fn mouse_after(input: &[u8]) -> (MouseEvent, MouseFormat) {
        let mut stream = Stream::new(TerminalHandler::new(
            Terminal::new(Options::default()).unwrap(),
        ));
        stream.feed(input);
        let size = mouse_encode::Size {
            screen_width: 800.0,
            screen_height: 480.0,
            cell_width: 10.0,
            cell_height: 20.0,
            padding: Default::default(),
        };
        let options = stream.terminal().mouse_encode_options(size, true);
        assert_eq!((options.size, options.any_button_pressed), (size, true));
        (options.event, options.format)
    }

    #[test]
    fn the_last_mouse_mode_decides() {
        for (input, event) in [
            (&b""[..], MouseEvent::None),
            (b"\x1b[?1000h", MouseEvent::Normal),
            (b"\x1b[?1003h\x1b[?1000h", MouseEvent::Normal),
            (b"\x1b[?1003h\x1b[?1000h\x1b[?1000l", MouseEvent::None),
            (b"\x1b[?1002h\x1b[?1003h\x1b[?1003l", MouseEvent::None),
        ] {
            assert_eq!(mouse_after(input), (event, MouseFormat::X10));
        }
        let input = b"\x1b[?1016h\x1b[?1006h";
        assert_eq!(mouse_after(input), (MouseEvent::None, MouseFormat::Sgr));
    }
}
