//! Key presses and mouse events that show which input settings a terminal has.
//!
//! Each engine takes its encoder options from its own terminal and encodes these, so a mode that
//! is stored wrongly or read from the wrong place shows up as different bytes.

use std::fmt::Write as _;

use qwertty_term_input::key::{Action, Key, KeyEvent};
use qwertty_term_input::key_encode::{self, KittyFlags};
use qwertty_term_input::key_mods::{Mods, OptionAsAlt};
use qwertty_term_input::mouse::{self, Button};
use qwertty_term_input::mouse_encode::{self, MouseEvent, MouseFormat, Pos, Size};
use qwertty_term_vt::modes::Mode;
use qwertty_term_vt::terminal::{self, Terminal};

use crate::state::CELL_SIZE;

/// Print what each event is encoded as.
pub(crate) fn text(
    mut key: impl FnMut(&KeyEvent) -> Vec<u8>,
    mut mouse: impl FnMut(&mouse_encode::Event) -> Vec<u8>,
) -> String {
    let mut out = String::new();
    for event in keys() {
        let bytes = crate::encode_escaped_stream(&key(&event));
        let _ = write!(
            out,
            "\n{:?} {:?} {:#x}: {bytes}",
            event.action,
            event.key,
            event.mods.int()
        );
    }
    for event in clicks() {
        let bytes = crate::encode_escaped_stream(&mouse(&event));
        let _ = write!(out, "\n{:?} {:?}: {bytes}", event.action, event.button);
    }
    out
}

fn keys() -> Vec<KeyEvent> {
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let num_lock = Mods {
        num_lock: true,
        ..Mods::default()
    };
    [
        (Action::Press, Key::ArrowUp, Mods::default(), "", 0),
        (Action::Press, Key::Numpad1, Mods::default(), "1", 0x31),
        (Action::Press, Key::Numpad1, num_lock, "1", 0x31),
        (Action::Press, Key::Backspace, Mods::default(), "", 0),
        (Action::Press, Key::KeyA, alt, "a", 0x61),
        (Action::Press, Key::KeyI, ctrl, "", 0x69),
        (Action::Press, Key::KeyA, shift, "A", 0x61),
        (Action::Press, Key::Enter, shift, "", 0),
        (Action::Release, Key::KeyA, Mods::default(), "", 0x61),
    ]
    .map(|(action, key, mods, text, unshifted_codepoint)| KeyEvent {
        action,
        key,
        mods,
        consumed_mods: Mods::default(),
        composing: false,
        utf8: text.to_string(),
        unshifted_codepoint,
    })
    .to_vec()
}

fn clicks() -> Vec<mouse_encode::Event> {
    let (width, height) = (CELL_SIZE.0 as f32, CELL_SIZE.1 as f32);
    [
        (mouse::Action::Press, Some(Button::Left), 0.5),
        (mouse::Action::Motion, Some(Button::Left), 1.5),
        // Within the same cell, which only pixel reports show.
        (mouse::Action::Motion, Some(Button::Left), 1.75),
        (mouse::Action::Release, Some(Button::Left), 1.75),
        (mouse::Action::Motion, None, 2.5),
        // Beyond what the oldest format can hold.
        (mouse::Action::Press, Some(Button::Right), 250.5),
        (mouse::Action::Press, Some(Button::Four), 0.5),
    ]
    .map(|(action, button, column)| mouse_encode::Event {
        action,
        button,
        mods: Mods::default(),
        pos: Pos {
            x: width * column,
            y: height * 0.5,
        },
    })
    .to_vec()
}

/// The mouse options that do not depend on the terminal: a grid wide enough for every event.
pub(crate) fn view() -> mouse_encode::Options {
    let (width, height) = (f64::from(CELL_SIZE.0), f64::from(CELL_SIZE.1));
    mouse_encode::Options {
        event: MouseEvent::None,
        format: MouseFormat::X10,
        size: Size {
            screen_width: width * 300.0,
            screen_height: height * 10.0,
            cell_width: width,
            cell_height: height,
            padding: mouse_encode::Padding {
                top: 0.0,
                bottom: 0.0,
                right: 0.0,
                left: 0.0,
            },
        },
        any_button_pressed: false,
    }
}

/// Encode with the options a Rust terminal asks for, as `ghostty_*_encoder_set_from_terminal` do.
pub(crate) fn rust_text(t: &Terminal) -> String {
    let keys = key_encode::Options {
        alt_esc_prefix: t.modes.get(Mode::AltEscPrefix),
        cursor_key_application: t.modes.get(Mode::CursorKeys),
        keypad_key_application: t.modes.get(Mode::KeypadKeys),
        backarrow_key_mode: t.modes.get(Mode::BackarrowKeyMode),
        ignore_keypad_with_numlock: t.modes.get(Mode::IgnoreKeypadWithNumlock),
        modify_other_keys_state_2: t.flags.modify_other_keys_2,
        kitty_flags: KittyFlags::from_bits(t.screen().kitty_keyboard.current().int()),
        macos_option_as_alt: OptionAsAlt::False,
    };
    let clicks = mouse_encode::Options {
        event: match t.flags.mouse_event {
            terminal::MouseEvent::None => MouseEvent::None,
            terminal::MouseEvent::X10 => MouseEvent::X10,
            terminal::MouseEvent::Normal => MouseEvent::Normal,
            terminal::MouseEvent::Button => MouseEvent::Button,
            terminal::MouseEvent::Any => MouseEvent::Any,
        },
        format: match t.flags.mouse_format {
            terminal::MouseFormat::X10 => MouseFormat::X10,
            terminal::MouseFormat::Utf8 => MouseFormat::Utf8,
            terminal::MouseFormat::Sgr => MouseFormat::Sgr,
            terminal::MouseFormat::Urxvt => MouseFormat::Urxvt,
            terminal::MouseFormat::SgrPixels => MouseFormat::SgrPixels,
        },
        ..view()
    };
    let mut last_cell = None;
    text(
        |event| key_encode::encode(event, &keys),
        |event| mouse_encode::encode(*event, &clicks, &mut last_cell),
    )
}
