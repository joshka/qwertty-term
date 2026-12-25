//! GDK key event → PTY bytes translation (the platform-free half of keyboard
//! input, factored out so it unit-tests without a running GTK event loop).
//!
//! This is the Linux analog of the macOS `crate::input::translate` path in the
//! `qwertty-term` app crate: a raw platform key event is turned into a
//! [`qwertty_term_input::key::KeyEvent`] and handed to the shared
//! [`key_encode::encode`] encoder, whose bytes are what we write to the pty.
//! Only the event *source* differs (GDK keyval/keycode/`ModifierType` here vs.
//! `NSEvent` on macOS); the encoder is identical.
//!
//! Mirrors `Surface.keyEvent` (`src/apprt/gtk/class/surface.zig:1304` at `44d45fd82`), without its
//! input method half: dead keys and compose need a `GtkIMMulticontext`.

use qwertty_term_input::key::{Action, Key, KeyEvent};
use qwertty_term_input::key_encode::{self, Options as EncodeOptions};
use qwertty_term_input::key_mods::{ModSide, Mods, Side};

// GDK `ModifierType` bit values (stable ABI; see `gdk/gdkenums.h`). Redefined
// here so this module (and its tests) stay free of a GTK dependency — the GTK
// handler passes `ModifierType::bits()`.
const GDK_SHIFT_MASK: u32 = 1 << 0;
const GDK_LOCK_MASK: u32 = 1 << 1; // Caps Lock
const GDK_CONTROL_MASK: u32 = 1 << 2;
const GDK_ALT_MASK: u32 = 1 << 3; // a.k.a. MOD1
const GDK_SUPER_MASK: u32 = 1 << 26;

// Common GDK/X11 keysym values we translate directly (see
// `gdk/gdkkeysyms.h`). Only the set this chunk targets (ASCII printables are
// handled generically via the Latin-1 / direct-Unicode ranges below).
const KEY_BACKSPACE: u32 = 0xFF08;
const KEY_TAB: u32 = 0xFF09;
const KEY_ISO_LEFT_TAB: u32 = 0xFE20; // Shift+Tab
const KEY_RETURN: u32 = 0xFF0D;
const KEY_ESCAPE: u32 = 0xFF1B;
const KEY_HOME: u32 = 0xFF50;
const KEY_LEFT: u32 = 0xFF51;
const KEY_UP: u32 = 0xFF52;
const KEY_RIGHT: u32 = 0xFF53;
const KEY_DOWN: u32 = 0xFF54;
const KEY_PAGE_UP: u32 = 0xFF55;
const KEY_PAGE_DOWN: u32 = 0xFF56;
const KEY_END: u32 = 0xFF57;
const KEY_INSERT: u32 = 0xFF63;
const KEY_DELETE: u32 = 0xFFFF;
const KEY_SHIFT_L: u32 = 0xFFE1;
const KEY_SHIFT_R: u32 = 0xFFE2;
const KEY_CONTROL_L: u32 = 0xFFE3;
const KEY_CONTROL_R: u32 = 0xFFE4;
const KEY_CAPS_LOCK: u32 = 0xFFE5;
const KEY_ALT_L: u32 = 0xFFE9;
const KEY_ALT_R: u32 = 0xFFEA;
const KEY_SUPER_L: u32 = 0xFFEB;
const KEY_SUPER_R: u32 = 0xFFEC;
const KEY_NUM_LOCK: u32 = 0xFF7F;

/// A GDK key event, in types that need no GTK.
#[derive(Debug, Clone, Copy, Default)]
pub struct GdkKey {
    pub keyval: u32,
    /// The hardware keycode, which on Linux is the XKB one.
    pub keycode: u32,
    /// The character of `keyval` (`gdk_keyval_to_unicode`).
    pub text: Option<char>,
    /// The character that the key types without modifiers in the active layout.
    pub unshifted: Option<char>,
    /// The `ModifierType` bits of the modifiers that are down.
    pub state: u32,
    /// The ones among them that went into choosing `keyval`.
    pub consumed: u32,
}

/// Map a GDK keyval to the key it names, for keys that don't type a character and for the keypad.
/// The keyval comes first for these, so that XKB options such as swapping Caps Lock and Escape
/// work. Port of `keymap` in `src/apprt/gtk/key.zig`.
fn named_key(keyval: u32) -> Option<Key> {
    Some(match keyval {
        KEY_BACKSPACE => Key::Backspace,
        KEY_TAB | KEY_ISO_LEFT_TAB => Key::Tab,
        KEY_RETURN => Key::Enter,
        KEY_ESCAPE => Key::Escape,
        KEY_HOME => Key::Home,
        KEY_LEFT => Key::ArrowLeft,
        KEY_UP => Key::ArrowUp,
        KEY_RIGHT => Key::ArrowRight,
        KEY_DOWN => Key::ArrowDown,
        KEY_PAGE_UP => Key::PageUp,
        KEY_PAGE_DOWN => Key::PageDown,
        KEY_END => Key::End,
        KEY_INSERT => Key::Insert,
        KEY_DELETE => Key::Delete,
        KEY_SHIFT_L => Key::ShiftLeft,
        KEY_SHIFT_R => Key::ShiftRight,
        KEY_CONTROL_L => Key::ControlLeft,
        KEY_CONTROL_R => Key::ControlRight,
        KEY_CAPS_LOCK => Key::CapsLock,
        KEY_NUM_LOCK => Key::NumLock,
        KEY_ALT_L => Key::AltLeft,
        KEY_ALT_R => Key::AltRight,
        KEY_SUPER_L => Key::MetaLeft,
        KEY_SUPER_R => Key::MetaRight,
        // The keypad: `KP_Enter`, then the keys without Num Lock, then those with it.
        0xFF8D => Key::NumpadEnter,
        0xFF95 => Key::NumpadHome,
        0xFF96 => Key::NumpadLeft,
        0xFF97 => Key::NumpadUp,
        0xFF98 => Key::NumpadRight,
        0xFF99 => Key::NumpadDown,
        0xFF9A => Key::NumpadPageUp,
        0xFF9B => Key::NumpadPageDown,
        0xFF9C => Key::NumpadEnd,
        0xFF9D => Key::NumpadBegin,
        0xFF9E => Key::NumpadInsert,
        0xFF9F => Key::NumpadDelete,
        0xFFAA => Key::NumpadMultiply,
        0xFFAB => Key::NumpadAdd,
        0xFFAC => Key::NumpadSeparator,
        0xFFAD => Key::NumpadSubtract,
        0xFFAE => Key::NumpadDecimal,
        0xFFAF => Key::NumpadDivide,
        0xFFB0 => Key::Numpad0,
        0xFFB1 => Key::Numpad1,
        0xFFB2 => Key::Numpad2,
        0xFFB3 => Key::Numpad3,
        0xFFB4 => Key::Numpad4,
        0xFFB5 => Key::Numpad5,
        0xFFB6 => Key::Numpad6,
        0xFFB7 => Key::Numpad7,
        0xFFB8 => Key::Numpad8,
        0xFFB9 => Key::Numpad9,
        0xFFBD => Key::NumpadEqual,
        _ => return None,
    })
}

/// Whether a keyval is a modifier that has no [`Key`], such as AltGr. XKB can put one on any key,
/// so it must not count as the key in that place. Port of `isModifierKeyval` in
/// `src/apprt/gtk/key.zig:254`.
fn is_other_modifier(keyval: u32) -> bool {
    // ISO_Lock to ISO_Last_Group_Lock and ISO_Level5_*, Mode_switch, Shift_Lock to Hyper_R.
    matches!(keyval, 0xFE01..=0xFE13 | 0xFF7E | 0xFFE6..=0xFFEE)
}

/// The XKB column of `src/input/keycodes.zig` at `44d45fd82`, for the keys that [`Key`] has.
#[rustfmt::skip]
const XKB_KEYS: &[(u32, Key)] = &[
    (0x09, Key::Escape), (0x0a, Key::Digit1), (0x0b, Key::Digit2), (0x0c, Key::Digit3),
    (0x0d, Key::Digit4), (0x0e, Key::Digit5), (0x0f, Key::Digit6), (0x10, Key::Digit7),
    (0x11, Key::Digit8), (0x12, Key::Digit9), (0x13, Key::Digit0), (0x14, Key::Minus),
    (0x15, Key::Equal), (0x16, Key::Backspace), (0x17, Key::Tab), (0x18, Key::KeyQ),
    (0x19, Key::KeyW), (0x1a, Key::KeyE), (0x1b, Key::KeyR), (0x1c, Key::KeyT), (0x1d, Key::KeyY),
    (0x1e, Key::KeyU), (0x1f, Key::KeyI), (0x20, Key::KeyO), (0x21, Key::KeyP),
    (0x22, Key::BracketLeft), (0x23, Key::BracketRight), (0x24, Key::Enter),
    (0x25, Key::ControlLeft), (0x26, Key::KeyA), (0x27, Key::KeyS), (0x28, Key::KeyD),
    (0x29, Key::KeyF), (0x2a, Key::KeyG), (0x2b, Key::KeyH), (0x2c, Key::KeyJ), (0x2d, Key::KeyK),
    (0x2e, Key::KeyL), (0x2f, Key::Semicolon), (0x30, Key::Quote), (0x31, Key::Backquote),
    (0x32, Key::ShiftLeft), (0x33, Key::Backslash), (0x34, Key::KeyZ), (0x35, Key::KeyX),
    (0x36, Key::KeyC), (0x37, Key::KeyV), (0x38, Key::KeyB), (0x39, Key::KeyN), (0x3a, Key::KeyM),
    (0x3b, Key::Comma), (0x3c, Key::Period), (0x3d, Key::Slash), (0x3e, Key::ShiftRight),
    (0x3f, Key::NumpadMultiply), (0x40, Key::AltLeft), (0x41, Key::Space), (0x42, Key::CapsLock),
    (0x43, Key::F1), (0x44, Key::F2), (0x45, Key::F3), (0x46, Key::F4), (0x47, Key::F5),
    (0x48, Key::F6), (0x49, Key::F7), (0x4a, Key::F8), (0x4b, Key::F9), (0x4c, Key::F10),
    (0x4d, Key::NumLock), (0x4e, Key::ScrollLock), (0x4f, Key::Numpad7), (0x50, Key::Numpad8),
    (0x51, Key::Numpad9), (0x52, Key::NumpadSubtract), (0x53, Key::Numpad4), (0x54, Key::Numpad5),
    (0x55, Key::Numpad6), (0x56, Key::NumpadAdd), (0x57, Key::Numpad1), (0x58, Key::Numpad2),
    (0x59, Key::Numpad3), (0x5a, Key::Numpad0), (0x5b, Key::NumpadDecimal),
    (0x5e, Key::IntlBackslash), (0x5f, Key::F11), (0x60, Key::F12), (0x61, Key::IntlRo),
    (0x64, Key::Convert), (0x65, Key::KanaMode), (0x66, Key::NonConvert), (0x68, Key::NumpadEnter),
    (0x69, Key::ControlRight), (0x6a, Key::NumpadDivide), (0x6b, Key::PrintScreen),
    (0x6c, Key::AltRight), (0x6e, Key::Home), (0x6f, Key::ArrowUp), (0x70, Key::PageUp),
    (0x71, Key::ArrowLeft), (0x72, Key::ArrowRight), (0x73, Key::End), (0x74, Key::ArrowDown),
    (0x75, Key::PageDown), (0x76, Key::Insert), (0x77, Key::Delete), (0x79, Key::AudioVolumeMute),
    (0x7a, Key::AudioVolumeDown), (0x7b, Key::AudioVolumeUp), (0x7c, Key::Power),
    (0x7d, Key::NumpadEqual), (0x7f, Key::Pause), (0x81, Key::NumpadComma), (0x84, Key::IntlYen),
    (0x85, Key::MetaLeft), (0x86, Key::MetaRight), (0x87, Key::ContextMenu),
    (0x88, Key::BrowserStop), (0x8d, Key::Copy), (0x8f, Key::Paste), (0x91, Key::Cut),
    (0x92, Key::Help), (0x94, Key::LaunchApp2), (0x96, Key::Sleep), (0x97, Key::WakeUp),
    (0x98, Key::LaunchApp1), (0xa3, Key::LaunchMail), (0xa4, Key::BrowserFavorites),
    (0xa6, Key::BrowserBack), (0xa7, Key::BrowserForward), (0xa9, Key::Eject),
    (0xab, Key::MediaTrackNext), (0xac, Key::MediaPlayPause), (0xad, Key::MediaTrackPrevious),
    (0xae, Key::MediaStop), (0xb3, Key::MediaSelect), (0xb4, Key::BrowserHome),
    (0xb5, Key::BrowserRefresh), (0xbb, Key::NumpadParenLeft), (0xbc, Key::NumpadParenRight),
    (0xbf, Key::F13), (0xc0, Key::F14), (0xc1, Key::F15), (0xc2, Key::F16), (0xc3, Key::F17),
    (0xc4, Key::F18), (0xc5, Key::F19), (0xc6, Key::F20), (0xc7, Key::F21), (0xc8, Key::F22),
    (0xc9, Key::F23), (0xca, Key::F24), (0xe1, Key::BrowserSearch),
];

/// The physical [`Key`] of an event. Port of `remapKey` (`src/apprt/gtk/key.zig:235`).
fn physical_key(event: &GdkKey) -> Key {
    if let Some(key) = named_key(event.keyval) {
        return key;
    }
    if is_other_modifier(event.keyval) {
        return Key::Unidentified;
    }
    let entry = XKB_KEYS.iter().find(|(code, _)| *code == event.keycode);
    entry.map_or(Key::Unidentified, |(_, key)| *key)
}

/// Build [`Mods`] from a GDK `ModifierType` bitfield, which doesn't tell left from right.
pub fn mods_from_gdk_state(state: u32) -> Mods {
    Mods {
        shift: state & GDK_SHIFT_MASK != 0,
        ctrl: state & GDK_CONTROL_MASK != 0,
        alt: state & GDK_ALT_MASK != 0,
        super_: state & GDK_SUPER_MASK != 0,
        caps_lock: state & GDK_LOCK_MASK != 0,
        num_lock: false,
        sides: Side::default(),
    }
}

/// Assemble a [`KeyEvent`]. Port of `surface.zig:1412-1489` at `44d45fd82`.
fn build_key_event(action: Action, event: &GdkKey) -> KeyEvent {
    let key = physical_key(event);
    let mut mods = mods_from_gdk_state(event.state);
    // GDK's state is from before the event, so it lacks a modifier that is being pressed.
    let (down, side) = (action != Action::Release, ModSide::Right);
    match key {
        Key::ShiftLeft => mods.shift = down,
        Key::ShiftRight => (mods.shift, mods.sides.shift) = (down, side),
        Key::ControlLeft => mods.ctrl = down,
        Key::ControlRight => (mods.ctrl, mods.sides.ctrl) = (down, side),
        Key::AltLeft => mods.alt = down,
        Key::AltRight => (mods.alt, mods.sides.alt) = (down, side),
        Key::MetaLeft => mods.super_ = down,
        Key::MetaRight => (mods.super_, mods.sides.super_) = (down, side),
        _ => {}
    }

    KeyEvent {
        action,
        key,
        mods,
        consumed_mods: mods_from_gdk_state(event.consumed),
        composing: false,
        // The encoder makes control characters (Enter, Tab) from the key.
        utf8: event
            .text
            .filter(|c| !c.is_control())
            .map(String::from)
            .unwrap_or_default(),
        unshifted_codepoint: event.unshifted.map_or(0, u32::from),
    }
}

/// Translate a GDK key event into the bytes for the pty, with the encoder options that the program
/// asked for. `None` if it encodes to nothing (a bare modifier, or a release with the legacy
/// encoder).
pub fn gdk_key_to_bytes(action: Action, event: &GdkKey, opts: &EncodeOptions) -> Option<Vec<u8>> {
    let bytes = key_encode::encode(&build_key_event(action, event), opts);
    if bytes.is_empty() { None } else { Some(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The event of a key on a US keyboard, with what GDK says about it.
    fn us(keyval: u32) -> GdkKey {
        let ascii = u8::try_from(keyval).ok().filter(u8::is_ascii_graphic);
        let key = ascii.and_then(|c| Key::from_ascii(c.to_ascii_lowercase()));
        let entry = XKB_KEYS.iter().find(|(_, k)| Some(*k) == key);
        GdkKey {
            keyval,
            keycode: entry.map_or(0, |(code, _)| *code),
            text: ascii.or((keyval == 0x20).then_some(b' ')).map(char::from),
            unshifted: ascii.map(|c| char::from(c.to_ascii_lowercase())),
            ..GdkKey::default()
        }
    }

    fn bytes(event: GdkKey, opts: &EncodeOptions) -> Vec<u8> {
        gdk_key_to_bytes(Action::Press, &event, opts).unwrap_or_default()
    }

    fn press(keyval: u32) -> Option<Vec<u8>> {
        gdk_key_to_bytes(Action::Press, &us(keyval), &EncodeOptions::default())
    }

    fn press_mods(keyval: u32, state: u32) -> Option<Vec<u8>> {
        let event = GdkKey {
            state,
            ..us(keyval)
        };
        gdk_key_to_bytes(Action::Press, &event, &EncodeOptions::default())
    }

    /// The key in the place of the US `c`, on a Russian layout.
    const RUSSIAN_ES: GdkKey = GdkKey {
        keyval: 0x6D3,
        keycode: 0x36,
        text: Some('\u{441}'),
        unshifted: Some('\u{441}'),
        state: 0,
        consumed: 0,
    };

    #[test]
    fn other_scripts_type_their_letters() {
        let opts = EncodeOptions::default();
        assert_eq!(bytes(RUSSIAN_ES, &opts), "\u{441}".as_bytes());
        // Greek alpha, on the key of the US `a`.
        let alpha = GdkKey {
            keyval: 0x7E1,
            keycode: 0x26,
            text: Some('\u{3b1}'),
            unshifted: Some('\u{3b1}'),
            ..GdkKey::default()
        };
        assert_eq!(bytes(alpha, &opts), "\u{3b1}".as_bytes());
    }

    /// Control works by the place of the key, as in other terminals.
    #[test]
    fn ctrl_c_works_on_a_russian_layout() {
        let event = GdkKey {
            state: GDK_CONTROL_MASK,
            ..RUSSIAN_ES
        };
        assert_eq!(bytes(event, &EncodeOptions::default()), [3]);
    }

    #[test]
    fn arrows_follow_the_cursor_key_mode() {
        let mut engine = qwertty_term::engine::Engine::new(10, 2);
        assert_eq!(bytes(us(KEY_UP), &engine.key_encode_options()), b"\x1b[A");
        engine.write(b"\x1b[?1h");
        assert_eq!(bytes(us(KEY_UP), &engine.key_encode_options()), b"\x1bOA");
    }

    #[test]
    fn kitty_protocol_reports_what_the_program_asked_for() {
        let mut engine = qwertty_term::engine::Engine::new(10, 2);
        // Disambiguate, and report releases.
        engine.write(b"\x1b[>3u");
        let opts = engine.key_encode_options();
        assert_eq!(bytes(us(KEY_ESCAPE), &opts), b"\x1b[27u");
        let alt_b = GdkKey {
            state: GDK_ALT_MASK,
            ..us(0x62)
        };
        assert_eq!(bytes(alt_b, &opts), b"\x1b[98;3u");
        assert_eq!(
            gdk_key_to_bytes(Action::Release, &alt_b, &opts),
            Some(b"\x1b[98;3:3u".to_vec())
        );
        // The key in its own script, with Control.
        let event = GdkKey {
            state: GDK_CONTROL_MASK,
            ..RUSSIAN_ES
        };
        assert_eq!(bytes(event, &opts), b"\x1b[1089;5u");
    }

    #[test]
    fn alt_sends_an_escape_prefix() {
        if cfg!(target_os = "macos") {
            return; // The encoder has other rules for Option.
        }
        // The prefix is a terminal mode (1036) that starts on.
        let opts = qwertty_term::engine::Engine::new(10, 2).key_encode_options();
        let alt_b = GdkKey {
            state: GDK_ALT_MASK,
            ..us(0x62)
        };
        assert_eq!(bytes(alt_b, &opts), b"\x1bb");
    }

    #[test]
    fn keypad_and_function_keys() {
        let kp = |keyval, text| GdkKey {
            keyval,
            text,
            ..GdkKey::default()
        };
        let opts = EncodeOptions::default();
        assert_eq!(bytes(kp(0xFFB5, Some('5')), &opts), b"5");
        assert_eq!(bytes(kp(0xFF97, None), &opts), b"\x1b[A");
        assert_eq!(bytes(kp(0xFF8D, None), &opts), b"\r");
        let f5 = GdkKey {
            keyval: 0xFFC2,
            keycode: 0x47,
            ..GdkKey::default()
        };
        assert_eq!(bytes(f5, &opts), b"\x1b[15~");
    }

    /// AltGr sits on the right Alt key, but it isn't Alt.
    #[test]
    fn altgr_is_not_a_key() {
        let altgr = GdkKey {
            keyval: 0xFE03,
            keycode: 0x6c,
            ..GdkKey::default()
        };
        assert_eq!(physical_key(&altgr), Key::Unidentified);
    }

    #[test]
    fn printable_ascii_types_itself() {
        assert_eq!(press(0x68), Some(b"h".to_vec())); // 'h'
        assert_eq!(press(0x20), Some(b" ".to_vec())); // space
        assert_eq!(press(0x41), Some(b"A".to_vec())); // shifted 'A' keyval
    }

    #[test]
    fn hello_sequence() {
        let mut out = Vec::new();
        for &kv in &[0x68u32, 0x65, 0x6c, 0x6c, 0x6f, KEY_RETURN] {
            if let Some(b) = press(kv) {
                out.extend_from_slice(&b);
            }
        }
        assert_eq!(out, b"hello\r");
    }

    #[test]
    fn named_keys() {
        assert_eq!(press(KEY_RETURN), Some(b"\r".to_vec()));
        assert_eq!(press(KEY_TAB), Some(b"\t".to_vec()));
        assert_eq!(press(KEY_BACKSPACE), Some(b"\x7f".to_vec()));
        assert_eq!(press(KEY_ESCAPE), Some(b"\x1b".to_vec()));
    }

    #[test]
    fn arrows_default_cursor_mode() {
        assert_eq!(press(KEY_UP), Some(b"\x1b[A".to_vec()));
        assert_eq!(press(KEY_DOWN), Some(b"\x1b[B".to_vec()));
        assert_eq!(press(KEY_RIGHT), Some(b"\x1b[C".to_vec()));
        assert_eq!(press(KEY_LEFT), Some(b"\x1b[D".to_vec()));
    }

    #[test]
    fn ctrl_c_is_etx() {
        // Ctrl+C → 0x03. GDK delivers keyval 'c' with the control bit set.
        assert_eq!(press_mods(0x63, GDK_CONTROL_MASK), Some(vec![0x03]));
    }

    #[test]
    fn ctrl_d_is_eot() {
        assert_eq!(press_mods(0x64, GDK_CONTROL_MASK), Some(vec![0x04]));
    }

    #[test]
    fn bare_modifier_encodes_nothing() {
        assert_eq!(press_mods(KEY_CONTROL_L, GDK_CONTROL_MASK), None);
        assert_eq!(press_mods(KEY_SHIFT_L, GDK_SHIFT_MASK), None);
    }

    #[test]
    fn delete_sends_csi() {
        assert_eq!(press(KEY_DELETE), Some(b"\x1b[3~".to_vec()));
    }

    #[test]
    fn key_mapping_is_layout_independent() {
        assert_eq!(physical_key(&us(0x61)), Key::KeyA); // 'a'
        assert_eq!(physical_key(&us(0x41)), Key::KeyA); // 'A'
        assert_eq!(physical_key(&us(KEY_UP)), Key::ArrowUp);
        assert_eq!(physical_key(&RUSSIAN_ES), Key::KeyC);
    }

    /// End-to-end proof of the keyboard loop with the REAL translation
    /// function, no GTK event injection: script GDK keyvals for `h e l l o
    /// Enter` through [`gdk_key_to_bytes`], write the encoded bytes to a pty
    /// master, and read the line-discipline echo back — asserting it carries
    /// "hello". This exercises exactly the encode→pty path the GTK key handler
    /// runs; only the event source (a scripted keyval list vs. a live
    /// `EventControllerKey`) differs.
    ///
    /// Uses a raw `qwertty_term_termio::pty` pair (cooked mode, ECHO on by
    /// default) rather than spawning a shell, so the echo is deterministic and
    /// doesn't depend on any program being present.
    #[test]
    fn keyboard_echo_round_trip() {
        use qwertty_term_termio::pty::{Pty, Winsize};
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let pty = Pty::open(Winsize::default()).expect("openpty");
        let (master, slave) = pty.into_parts();
        // One master handle to read the echo, one to write keystrokes.
        let master_read = master.try_clone().expect("clone master");
        let mut writer = std::fs::File::from(master);

        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let reader_buf = Arc::clone(&buf);
        let reader = std::thread::spawn(move || {
            let mut f = std::fs::File::from(master_read);
            let mut chunk = [0u8; 1024];
            loop {
                match f.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => reader_buf.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        });

        // Script the keyvals for "hello" + Enter and feed them through the same
        // translation the GTK handler uses.
        let opts = EncodeOptions::default();
        let keyvals = [0x68u32, 0x65, 0x6c, 0x6c, 0x6f, KEY_RETURN]; // h e l l o ⏎
        for kv in keyvals {
            if let Some(bytes) = gdk_key_to_bytes(Action::Press, &us(kv), &opts) {
                writer.write_all(&bytes).expect("write to pty");
            }
        }
        writer.flush().ok();

        // Poll the echo buffer until "hello" shows up (or time out).
        let deadline = Instant::now() + Duration::from_secs(5);
        let found = loop {
            if buf.lock().unwrap().windows(5).any(|w| w == b"hello") {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };

        let echo = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
        // Dropping the slave hangs up the master so the reader thread exits.
        drop(slave);
        let _ = reader.join();

        assert!(
            found,
            "pty did not echo 'hello' back (got {echo:?}); the encode→pty loop is broken",
        );
    }
}
