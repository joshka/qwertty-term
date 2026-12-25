//! macOS native (Carbon `kVK_*`) keycode → [`Key`] map.
//!
//! The table is [`qwertty_term_input::keymap`], which has every key of upstream's
//! `src/input/keycodes.zig` that a Mac keyboard can send.

pub use qwertty_term_input::keymap::key_from_macos_keycode;

#[cfg(test)]
mod tests {
    use qwertty_term_input::key::Key;

    use super::*;

    #[test]
    fn maps_common_keys() {
        assert_eq!(key_from_macos_keycode(0x00), Key::KeyA);
        assert_eq!(key_from_macos_keycode(0x08), Key::KeyC);
        assert_eq!(key_from_macos_keycode(0x24), Key::Enter);
        assert_eq!(key_from_macos_keycode(0x7B), Key::ArrowLeft);
    }

    #[test]
    fn maps_function_keys() {
        assert_eq!(key_from_macos_keycode(0x7A), Key::F1);
        assert_eq!(key_from_macos_keycode(0x6F), Key::F12);
        assert_eq!(key_from_macos_keycode(0x69), Key::F13);
        assert_eq!(key_from_macos_keycode(0x5A), Key::F20);
    }

    #[test]
    fn maps_numeric_keypad_help_and_menu() {
        assert_eq!(key_from_macos_keycode(0x4C), Key::NumpadEnter);
        assert_eq!(key_from_macos_keycode(0x52), Key::Numpad0);
        assert_eq!(key_from_macos_keycode(0x5C), Key::Numpad9);
        assert_eq!(key_from_macos_keycode(0x41), Key::NumpadDecimal);
        // The Help key is where other keyboards have Insert.
        assert_eq!(key_from_macos_keycode(0x72), Key::Insert);
        assert_eq!(key_from_macos_keycode(0x6E), Key::ContextMenu);
    }

    #[test]
    fn unknown_keycode_is_unidentified() {
        assert_eq!(key_from_macos_keycode(0xFF), Key::Unidentified);
    }
}
