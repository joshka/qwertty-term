//! Pure key-translation core: `NSEvent`-derived data → [`qwertty_term_input`] key
//! event → encoded PTY bytes.
//!
//! Lifted from the R5 spike (`spikes/appkit-input/src/translate.rs`) into
//! production form. Deliberately AppKit-free so it unit-tests without a running
//! event loop; the macOS view (`crate::input::view`) extracts the raw fields
//! from a real `NSEvent` and feeds them in. This mirrors upstream's split:
//! `NSEvent+Extension.swift::ghosttyKeyEvent` builds a plain C struct, then
//! `apprt/embedded.zig` turns it into an `input.KeyEvent` and hands it to the
//! shared encoder.
//!
//! Difference from the spike: the kitty-protocol flags and the other
//! mode-derived encoder knobs are *not* a static `Config` — they come live from
//! the terminal engine each keystroke (`Engine::key_encode_options`), so a
//! program that flips kitty flags or DECCKM mid-session encodes correctly. Only
//! `macos-option-as-alt` stays a user-config knob (carried in [`InputConfig`]).
//!
//! When Option acts as Alt, the view hides it from AppKit, as upstream's `keyDown` does. So the
//! text here is that of the key without Option, and only the modifiers still have it.

use qwertty_term_input::key::{Action, KeyEvent};
use qwertty_term_input::key_encode::{self, Options as EncodeOptions};
use qwertty_term_input::key_mods::{Layout, Mods, OptionAsAlt};

use super::keymap::key_from_macos_keycode;

/// The subset of an `NSEvent` (keyDown/keyUp) needed to build a key event,
/// reduced to plain Rust types. Populated from AppKit in `view.rs`.
#[derive(Debug, Clone, Default)]
pub struct RawKeyEvent {
    /// `NSEvent.keyCode` — the physical, layout-independent macOS virtual
    /// keycode.
    pub keycode: u16,
    /// Whether this is a repeat (`NSEvent.isARepeat`).
    pub is_repeat: bool,
    /// Whether this is a key-up (`keyUp:`) rather than key-down.
    pub is_up: bool,

    /// Raw device modifiers (before option-as-alt filtering).
    pub shift: bool,
    pub ctrl: bool,
    /// Physical Option key state. Whether it becomes `alt` for encoding depends
    /// on [`InputConfig::option_as_alt`].
    pub option: bool,
    /// Command (macOS `.command`) → ghostty `super`.
    pub command: bool,
    pub caps_lock: bool,

    /// Right-side variants from the `NX_DEVICER*KEYMASK` bits (upstream
    /// `ghosttyMods`). Set the `sides` field so option-as-alt Left/Right works.
    pub shift_right: bool,
    pub ctrl_right: bool,
    pub option_right: bool,
    pub command_right: bool,

    /// The UTF-8 text AppKit produced (`event.characters`, after upstream's
    /// control-char / PUA filtering in `ghosttyCharacters`). Empty if none.
    pub text: String,

    /// The unshifted codepoint (`characters(byApplyingModifiers: [])`), 0 if
    /// none. Matches `key_ev.unshifted_codepoint` upstream.
    pub unshifted_codepoint: u32,
}

impl RawKeyEvent {
    /// Text without a key, from an input method or dictation. Port of `committedTextAction`.
    pub fn committed_text(text: &str) -> Self {
        RawKeyEvent {
            // No key has this code.
            keycode: u16::MAX,
            text: text.to_string(),
            ..Default::default()
        }
    }

    /// Whether this is a modifier key itself, such as Shift.
    pub fn is_modifier(&self) -> bool {
        key_from_macos_keycode(self.keycode).modifier()
    }
}

/// The text of a key event. Port of `String.keyEventText`.
///
/// Control characters give no text, because the encoder works them out from the key. With text,
/// the encoder would count Option as used up by that text.
pub fn key_event_text(text: &str) -> String {
    match text.chars().next() {
        Some('\0'..='\x1F' | '\x7F') => String::new(),
        _ => text.to_string(),
    }
}

/// The text of a key that the input method ignored, from the characters AppKit has for it. Port of
/// `NSEvent.ghosttyCharacters`.
///
/// Control changes the characters, so `without_control` looks them up again without it. The encoder
/// needs them for keys such as Ctrl+Shift+Minus, where the key alone doesn't tell which character
/// the layout has.
pub fn text_of_characters(
    characters: &str,
    option: bool,
    without_control: impl FnOnce() -> String,
) -> String {
    let mut chars = characters.chars();
    match (chars.next(), chars.next()) {
        // This Option isn't Alt, so text would use it up, and Ctrl+Option+F would lose its Alt.
        (Some('\0'..='\x1F'), None) if option => String::new(),
        (Some('\0'..='\x1F'), None) => key_event_text(&without_control()),
        // AppKit has private codepoints for function keys.
        (Some('\u{F700}'..='\u{F8FF}'), None) => String::new(),
        _ => key_event_text(characters),
    }
}

/// User-config input knobs (not terminal state). The kitty/DECCKM/etc. encoder
/// options come live from the engine; only `macos-option-as-alt` lives here.
#[derive(Debug, Clone, Copy)]
pub struct InputConfig {
    /// Which Option keys act as Alt instead of typing characters such as `∫`.
    pub option_as_alt: OptionAsAlt,
}

impl InputConfig {
    /// `setting` is `macos-option-as-alt`. Without it, the keyboard layout with the ID that
    /// `layout_id` returns decides (upstream `encodeKeyOpts`, `Surface.zig:3444`).
    pub fn new(setting: Option<OptionAsAlt>, layout_id: impl FnOnce() -> Option<String>) -> Self {
        let option_as_alt = setting.unwrap_or_else(|| {
            layout_id()
                .and_then(|id| Layout::map_apple_id(&id))
                .unwrap_or_default()
                .detect_option_as_alt()
        });
        InputConfig { option_as_alt }
    }
}

impl Default for InputConfig {
    fn default() -> Self {
        InputConfig {
            option_as_alt: OptionAsAlt::False,
        }
    }
}

/// Build the raw (device) [`Mods`] from a [`RawKeyEvent`], BEFORE option-as-alt
/// filtering. Option always maps to `alt` here; the caller decides via
/// [`Mods::translation`] whether that survives for text translation. Mirrors
/// `Ghostty.ghosttyMods`.
pub fn mods_from_raw(raw: &RawKeyEvent) -> Mods {
    use qwertty_term_input::key_mods::Side;
    Mods {
        shift: raw.shift,
        ctrl: raw.ctrl,
        alt: raw.option,
        super_: raw.command,
        caps_lock: raw.caps_lock,
        num_lock: false,
        sides: Side {
            shift: side(raw.shift_right),
            ctrl: side(raw.ctrl_right),
            alt: side(raw.option_right),
            super_: side(raw.command_right),
        },
    }
}

fn side(is_right: bool) -> qwertty_term_input::key_mods::ModSide {
    use qwertty_term_input::key_mods::ModSide;
    if is_right {
        ModSide::Right
    } else {
        ModSide::Left
    }
}

/// Whether, under this option-as-alt config, the physical Option key should be
/// treated as Alt (bypassing IME/accent composition). Matches the decision
/// AppKit makes via `ghostty_surface_key_translation_mods`.
pub fn option_is_alt(raw: &RawKeyEvent, cfg: &InputConfig) -> bool {
    if !raw.option {
        return false;
    }
    let raw_mods = mods_from_raw(raw);
    let translated = raw_mods.translation(cfg.option_as_alt);
    raw_mods.alt && !translated.alt
}

/// Build a [`KeyEvent`] from raw AppKit data + config.
pub fn build_key_event(raw: &RawKeyEvent, cfg: &InputConfig) -> KeyEvent {
    let action = if raw.is_up {
        Action::Release
    } else if raw.is_repeat {
        Action::Repeat
    } else {
        Action::Press
    };

    let key = key_from_macos_keycode(raw.keycode);
    let mods = mods_from_raw(raw);
    let opt_alt = option_is_alt(raw, cfg);

    // Consumed-mods heuristic, matching upstream `ghosttyKeyEvent`: control and
    // command never contribute to text translation, and neither does an Option that is Alt.
    let mut consumed = mods;
    consumed.ctrl = false;
    consumed.super_ = false;
    if opt_alt {
        consumed.alt = false;
    }

    KeyEvent {
        action,
        key,
        mods,
        consumed_mods: consumed,
        composing: false,
        utf8: raw.text.clone(),
        unshifted_codepoint: raw.unshifted_codepoint,
    }
}

/// Full path: raw AppKit event + live encoder options → encoded PTY bytes.
///
/// `encode_opts` carries the terminal's live kitty/DECCKM/etc. state
/// (`Engine::key_encode_options`); `cfg` carries the user's option-as-alt knob,
/// applied to `encode_opts.macos_option_as_alt`.
///
/// Returns the bytes to write to the PTY. Empty means "nothing to send" (a bare
/// modifier, a Cmd-key that is menu/binding territory, or a legacy-path
/// release).
pub fn encode_raw(raw: &RawKeyEvent, cfg: &InputConfig, mut encode_opts: EncodeOptions) -> Vec<u8> {
    // Command/super keys must NOT reach the terminal encoder as text: on macOS
    // they are menu key-equivalents / bindings. The menu (via
    // performKeyEquivalent) gets first crack; anything that reaches keyDown with
    // Command held is swallowed here (menu territory) and produces no PTY bytes.
    // The Command key itself is a modifier, which programs can ask for.
    if raw.command && !raw.is_modifier() {
        return Vec::new();
    }

    encode_opts.macos_option_as_alt = cfg.option_as_alt;
    let event = build_key_event(raw, cfg);
    key_encode::encode(&event, &encode_opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwertty_term_input::key_encode::KittyFlags;

    fn kitty_disambiguate() -> EncodeOptions {
        EncodeOptions {
            kitty_flags: KittyFlags {
                disambiguate: true,
                ..KittyFlags::DISABLED
            },
            ..EncodeOptions::default()
        }
    }

    fn raw_char(keycode: u16, text: &str, unshifted: char) -> RawKeyEvent {
        RawKeyEvent {
            keycode,
            text: text.to_string(),
            unshifted_codepoint: unshifted as u32,
            ..Default::default()
        }
    }

    #[test]
    fn plain_a_passes_through_as_its_byte() {
        let raw = raw_char(0x00, "a", 'a');
        let bytes = encode_raw(&raw, &InputConfig::default(), kitty_disambiguate());
        assert_eq!(bytes, b"a");
    }

    /// End-to-end proof that a plain (legacy, non-kitty) shell — the state a
    /// freshly spawned `$SHELL` is in — encodes `l`, `s`, and Enter as the exact
    /// bytes the PTY expects. Guards suspect #4 (encoder regression) with the
    /// *default* engine options a real tab uses, not the kitty options the other
    /// tests exercise.
    #[test]
    fn typing_ls_enter_with_default_options_emits_expected_bytes() {
        let cfg = InputConfig::default();
        let opts = EncodeOptions::default();

        // 'l' (macOS keycode 0x25) -> the byte 'l'.
        let l = encode_raw(&raw_char(0x25, "l", 'l'), &cfg, opts);
        assert_eq!(l, b"l", "'l' should encode to its literal byte");

        // 's' (macOS keycode 0x01) -> the byte 's'.
        let s = encode_raw(&raw_char(0x01, "s", 's'), &cfg, opts);
        assert_eq!(s, b"s", "'s' should encode to its literal byte");

        // Enter/Return (macOS keycode 0x24) -> carriage return.
        let enter_raw = RawKeyEvent {
            keycode: 0x24,
            text: "\r".to_string(),
            unshifted_codepoint: '\r' as u32,
            ..Default::default()
        };
        let enter = encode_raw(&enter_raw, &cfg, opts);
        assert_eq!(enter, b"\r", "Enter should encode to CR");
    }

    #[test]
    fn ctrl_c_encodes_kitty_csi_u() {
        let mut raw = raw_char(0x08, "", 'c');
        raw.ctrl = true;
        let bytes = encode_raw(&raw, &InputConfig::default(), kitty_disambiguate());
        assert_eq!(bytes, b"\x1b[99;5u");
    }

    #[test]
    fn control_characters_are_not_text() {
        for text in ["", "\r", "\x03", "\x1b", "\x7f"] {
            assert_eq!(key_event_text(text), "", "{text:?}");
        }
        for text in [
            "a",
            " ",
            "~",
            "\u{80}",
            "\u{e9}",
            "e\u{301}",
            "\u{1F600}",
            "\u{F8FF}",
        ] {
            assert_eq!(key_event_text(text), text);
        }
    }

    /// AppKit's character for Backspace is DEL, with or without Option.
    #[test]
    fn option_backspace() {
        let mut raw = raw_char(0x33, &key_event_text("\x7f"), '\x7f');
        raw.option = true;
        let cfg = InputConfig::default();
        assert_eq!(encode_raw(&raw, &cfg, kitty_disambiguate()), b"\x1b[127;3u");
        assert_eq!(
            encode_raw(&raw, &cfg, EncodeOptions::default()),
            b"\x1b\x7f"
        );

        raw.option = false;
        assert_eq!(encode_raw(&raw, &cfg, kitty_disambiguate()), b"\x7f");
        assert_eq!(encode_raw(&raw, &cfg, EncodeOptions::default()), b"\x7f");
    }

    #[test]
    fn keypad_enter_help_and_f13() {
        let cfg = InputConfig::default();
        let legacy = EncodeOptions::default();
        let encode = |keycode, characters, opts| {
            encode_raw(
                &raw_char(
                    keycode,
                    &text_of_characters(characters, false, || characters.into()),
                    '\0',
                ),
                &cfg,
                opts,
            )
        };
        assert_eq!(encode(0x4C, "\x03", legacy), b"\r");
        assert_eq!(encode(0x4C, "\x03", kitty_disambiguate()), b"\x1b[57414u");
        assert_eq!(encode(0x72, "\u{F746}", legacy), b"\x1b[2~");
        assert_eq!(
            encode(0x69, "\u{F710}", kitty_disambiguate()),
            b"\x1b[57376u"
        );
    }

    #[test]
    fn command_keys_are_swallowed() {
        let mut raw = raw_char(0x09, "v", 'v');
        raw.command = true;
        let bytes = encode_raw(&raw, &InputConfig::default(), kitty_disambiguate());
        assert!(bytes.is_empty());
    }

    #[test]
    fn layout_decides_only_without_a_setting() {
        let with_layout =
            |id: Option<&str>| InputConfig::new(None, || id.map(str::to_string)).option_as_alt;
        for id in [
            "com.apple.keylayout.US",
            "com.apple.keylayout.USInternational",
        ] {
            assert_eq!(with_layout(Some(id)), OptionAsAlt::True, "{id}");
        }
        // As upstream, which lists only the two above.
        for id in [
            "com.apple.keylayout.ABC",
            "com.apple.keylayout.USExtended",
            "com.apple.keylayout.German",
            "com.apple.keylayout.UnicodeHexInput",
        ] {
            assert_eq!(with_layout(Some(id)), OptionAsAlt::False, "{id}");
        }
        assert_eq!(with_layout(None), OptionAsAlt::False);

        for setting in [OptionAsAlt::False, OptionAsAlt::Left] {
            let cfg = InputConfig::new(Some(setting), || panic!("the setting is enough"));
            assert_eq!(cfg.option_as_alt, setting);
        }
    }

    // The encoder has an Option key only on macOS.
    #[cfg(target_os = "macos")]
    #[test]
    fn option_is_alt_on_the_chosen_side() {
        use OptionAsAlt::*;
        for (option_as_alt, left, right) in [
            (False, false, false),
            (True, true, true),
            (Left, true, false),
            (Right, false, true),
        ] {
            let cfg = InputConfig { option_as_alt };
            for (option_right, expected) in [(false, left), (true, right)] {
                // What AppKit types with and without Option.
                let text = if expected { "b" } else { "\u{222b}" };
                let mut raw = raw_char(0x0B, text, 'b');
                raw.option = true;
                raw.option_right = option_right;
                assert_eq!(option_is_alt(&raw, &cfg), expected);

                let legacy = EncodeOptions {
                    alt_esc_prefix: true,
                    ..EncodeOptions::default()
                };
                let (in_legacy, in_kitty) = if expected {
                    ("\x1bb", "\x1b[98;3u")
                } else {
                    (text, text)
                };
                let encode = |opts| String::from_utf8(encode_raw(&raw, &cfg, opts)).unwrap();
                assert_eq!(encode(legacy), in_legacy, "{option_as_alt:?}");
                assert_eq!(encode(kitty_disambiguate()), in_kitty, "{option_as_alt:?}");
            }
        }
    }
}
