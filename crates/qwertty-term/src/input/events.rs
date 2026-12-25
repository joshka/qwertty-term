//! Decides which key events reach the program for one macOS event, without AppKit.
//!
//! The input method sees a keyDown first. [`Preedit`](super::preedit::Preedit) records what it did,
//! and [`key_down_events`] turns that into events for the encoder. Typed text goes through the
//! encoder like any other key, because programs can ask for more than the text: every key as an
//! escape code, key releases, or modifiers. Port of `keyDown`, `keyUp` and `flagsChanged` in
//! upstream's `SurfaceView_AppKit.swift`.

use qwertty_term_input::key::Key;

use super::keymap::key_from_macos_keycode;
use super::preedit::KeyDownResult;
use super::translate::{RawKeyEvent, key_event_text};

/// The events to encode for a keyDown.
pub fn key_down_events(raw: &RawKeyEvent, result: KeyDownResult) -> Vec<RawKeyEvent> {
    match result {
        KeyDownResult::Composing => Vec::new(),
        KeyDownResult::Key => vec![raw.clone()],
        KeyDownResult::Typed(texts) => texts
            .iter()
            .map(|text| RawKeyEvent {
                text: key_event_text(text),
                ..raw.clone()
            })
            .collect(),
        KeyDownResult::Committed(texts) => {
            let mut events: Vec<_> = texts
                .iter()
                .map(|text| RawKeyEvent {
                    is_repeat: raw.is_repeat,
                    ..RawKeyEvent::committed_text(text)
                })
                .collect();
            if acts_after_commit(raw) {
                events.push(RawKeyEvent {
                    text: String::new(),
                    ..raw.clone()
                });
            }
            events
        }
    }
}

/// Whether a key that made the input method commit its text should also do its own job. Port of
/// `shouldReplayCommittedPreeditKey`.
fn acts_after_commit(raw: &RawKeyEvent) -> bool {
    match key_from_macos_keycode(raw.keycode) {
        Key::ArrowDown | Key::ArrowRight | Key::ArrowUp => true,
        // Korean input methods already leave the cursor before the text after a plain left arrow.
        Key::ArrowLeft => raw.shift || raw.ctrl || raw.option || raw.command,
        _ => false,
    }
}

/// Whether a `flagsChanged:` event is a release (`true`) or a press (`false`) of its modifier key.
/// `None` if the key isn't a modifier. Port of `flagsChanged`.
pub fn modifier_is_up(raw: &RawKeyEvent) -> Option<bool> {
    // While both keys of a pair are down, releasing one leaves the modifier on. Only the right key
    // has a flag of its own here, as upstream.
    let down = match key_from_macos_keycode(raw.keycode) {
        Key::CapsLock => raw.caps_lock,
        Key::ShiftLeft => raw.shift,
        Key::ShiftRight => raw.shift && raw.shift_right,
        Key::ControlLeft => raw.ctrl,
        Key::ControlRight => raw.ctrl && raw.ctrl_right,
        Key::AltLeft => raw.option,
        Key::AltRight => raw.option && raw.option_right,
        Key::MetaLeft => raw.command,
        Key::MetaRight => raw.command && raw.command_right,
        _ => return None,
    };
    Some(!down)
}

/// The keys whose press went to the encoder, so that only those report a release.
///
/// Without this, a program would see the release of a key that ran a shortcut, that belonged to a
/// composition, or that was pressed in another pane.
#[derive(Debug, Default, Clone)]
pub struct PressedKeys(Vec<u16>);

impl PressedKeys {
    /// Records which `events` came from the keyDown `raw`.
    pub fn key_down(&mut self, raw: &RawKeyEvent, events: &[RawKeyEvent]) {
        self.0.retain(|&keycode| keycode != raw.keycode);
        // `encode_raw` sends nothing for a key with Command.
        if !raw.command && events.iter().any(|event| event.keycode == raw.keycode) {
            self.0.push(raw.keycode);
        }
    }

    /// Whether to report the release of `keycode`.
    pub fn key_up(&mut self, keycode: u16) -> bool {
        let before = self.0.len();
        self.0.retain(|&pressed| pressed != keycode);
        self.0.len() != before
    }
}

#[cfg(test)]
mod tests {
    use qwertty_term_input::key_encode::{KittyFlags, Options};

    use super::super::preedit::Preedit;
    use super::super::translate::{InputConfig, encode_raw, text_of_characters};
    use super::*;

    const A: u16 = 0x00;
    const C: u16 = 0x08;
    const E: u16 = 0x0E;
    const MINUS: u16 = 0x1B;
    const ENTER: u16 = 0x24;
    const TAB: u16 = 0x30;
    const SPACE: u16 = 0x31;
    const BACKSPACE: u16 = 0x33;
    const ESCAPE: u16 = 0x35;
    const KEYPAD_1: u16 = 0x53;
    const LEFT: u16 = 0x7B;
    const RIGHT: u16 = 0x7C;
    const UP: u16 = 0x7E;
    const SHIFT_LEFT: u16 = 0x38;
    const SHIFT_RIGHT: u16 = 0x3C;
    const COMMAND_LEFT: u16 = 0x37;

    /// A keyboard and an input method in front of the encoder, as in `TerminalView`.
    struct Keyboard {
        preedit: Preedit,
        pressed: PressedKeys,
        opts: Options,
    }

    /// What the input method does with a key.
    enum Ime<'a> {
        Ignore,
        Insert(&'a str),
        Mark(&'a str),
        CommitAndMark(&'a str, &'a str),
    }

    impl Keyboard {
        fn new(opts: Options) -> Self {
            Self {
                preedit: Preedit::new(),
                pressed: PressedKeys::default(),
                opts,
            }
        }

        fn legacy() -> Self {
            Self::new(Options::default())
        }

        fn kitty(kitty_flags: KittyFlags) -> Self {
            Self::new(Options {
                kitty_flags,
                ..Options::default()
            })
        }

        fn encode(&self, event: &RawKeyEvent) -> String {
            let bytes = encode_raw(event, &InputConfig::default(), self.opts);
            String::from_utf8(bytes).unwrap()
        }

        fn down(&mut self, raw: &RawKeyEvent, ime: Ime) -> String {
            self.preedit.begin_key_event();
            match ime {
                Ime::Ignore => {}
                Ime::Insert(text) => assert_eq!(self.preedit.commit(text), None),
                Ime::Mark(text) => self.preedit.set_marked(text),
                Ime::CommitAndMark(text, marked) => {
                    self.preedit.commit(text);
                    self.preedit.set_marked(marked);
                }
            }
            let events = key_down_events(raw, self.preedit.end_key_event());
            self.pressed.key_down(raw, &events);
            events.iter().map(|event| self.encode(event)).collect()
        }

        /// A key that types `raw.text`.
        fn types(&mut self, raw: &RawKeyEvent) -> String {
            self.down(raw, Ime::Insert(&raw.text))
        }

        fn up(&mut self, raw: &RawKeyEvent) -> String {
            if !self.pressed.key_up(raw.keycode) {
                return String::new();
            }
            self.encode(&RawKeyEvent {
                is_up: true,
                text: String::new(),
                ..raw.clone()
            })
        }
    }

    fn key(keycode: u16, text: &str, unshifted: char) -> RawKeyEvent {
        RawKeyEvent {
            keycode,
            text: text.to_string(),
            unshifted_codepoint: unshifted as u32,
            ..Default::default()
        }
    }

    fn shift(raw: RawKeyEvent) -> RawKeyEvent {
        RawKeyEvent { shift: true, ..raw }
    }

    fn ctrl(raw: RawKeyEvent) -> RawKeyEvent {
        RawKeyEvent { ctrl: true, ..raw }
    }

    fn option(raw: RawKeyEvent) -> RawKeyEvent {
        RawKeyEvent {
            option: true,
            ..raw
        }
    }

    fn command(raw: RawKeyEvent) -> RawKeyEvent {
        RawKeyEvent {
            command: true,
            ..raw
        }
    }

    fn repeat(raw: RawKeyEvent) -> RawKeyEvent {
        RawKeyEvent {
            is_repeat: true,
            ..raw
        }
    }

    const DISAMBIGUATE: KittyFlags = KittyFlags {
        disambiguate: true,
        ..KittyFlags::DISABLED
    };
    const EVENTS: KittyFlags = KittyFlags {
        report_events: true,
        ..DISAMBIGUATE
    };
    const ALL_KEYS: KittyFlags = KittyFlags {
        report_all: true,
        ..DISAMBIGUATE
    };

    /// Ordinary text is the same bytes as before in every mode that doesn't ask for more.
    #[test]
    fn ordinary_typing_sends_the_text() {
        let modes = [
            Options::default(),
            Options {
                alt_esc_prefix: true,
                ignore_keypad_with_numlock: true,
                ..Options::default()
            },
            Options {
                cursor_key_application: true,
                backarrow_key_mode: true,
                ..Options::default()
            },
            Options {
                kitty_flags: DISAMBIGUATE,
                ..Options::default()
            },
            Options {
                kitty_flags: EVENTS,
                ..Options::default()
            },
        ];
        for opts in modes {
            let mut keys = Keyboard::new(opts);
            // Every printable ASCII character, plain or with Shift, held down too.
            for c in ' '..='~' {
                let raw = key(A, &c.to_string(), c.to_ascii_lowercase());
                for raw in [raw.clone(), shift(raw)] {
                    assert_eq!(keys.types(&raw), c.to_string(), "{opts:?}");
                    assert_eq!(keys.types(&repeat(raw)), c.to_string(), "{opts:?}");
                }
            }
            // Layouts, Option, and input methods that type whole words.
            for text in [
                "\u{e9}",
                "\u{441}",
                "\u{df}",
                "\u{1F600}",
                "e\u{301}",
                "\u{3053}\u{3093}",
            ] {
                assert_eq!(keys.types(&key(C, text, 'c')), text, "{opts:?}");
                assert_eq!(keys.types(&option(key(C, text, 'c'))), text, "{opts:?}");
            }
            // Option+Shift+K. AppKit also uses this range for function keys.
            assert_eq!(
                keys.types(&option(shift(key(0x28, "\u{F8FF}", 'k')))),
                "\u{F8FF}"
            );
        }
    }

    #[test]
    fn caps_lock_types_capitals() {
        let raw = RawKeyEvent {
            caps_lock: true,
            ..key(A, "A", 'a')
        };
        assert_eq!(Keyboard::legacy().types(&raw), "A");
        assert_eq!(Keyboard::kitty(DISAMBIGUATE).types(&raw), "A");
    }

    #[test]
    fn keys_without_text() {
        for (raw, legacy, kitty) in [
            (key(ENTER, "", '\r'), "\r", "\r"),
            (key(TAB, "", '\t'), "\t", "\t"),
            (shift(key(TAB, "", '\t')), "\x1b[Z", "\x1b[9;2u"),
            (key(BACKSPACE, "", '\x7f'), "\x7f", "\x7f"),
            (key(ESCAPE, "", '\x1b'), "\x1b", "\x1b[27u"),
            (key(UP, "", '\u{F700}'), "\x1b[A", "\x1b[A"),
        ] {
            assert_eq!(Keyboard::legacy().down(&raw, Ime::Ignore), legacy);
            assert_eq!(Keyboard::kitty(DISAMBIGUATE).down(&raw, Ime::Ignore), kitty);
        }
    }

    #[test]
    fn control_keys() {
        for (raw, legacy, kitty) in [
            (ctrl(key(C, "c", 'c')), "\x03", "\x1b[99;5u"),
            (ctrl(key(SPACE, " ", ' ')), "\0", "\x1b[32;5u"),
            // A Russian layout: the key decides.
            (ctrl(key(C, "\u{441}", '\u{441}')), "\x03", "\x1b[1089;5u"),
            // Undo in Emacs.
            (ctrl(shift(key(MINUS, "_", '-'))), "\x1f", "\x1b[45;6u"),
            (ctrl(shift(key(A, "A", 'a'))), "\x1b[97;6u", "\x1b[97;6u"),
        ] {
            assert_eq!(Keyboard::legacy().down(&raw, Ime::Ignore), legacy);
            assert_eq!(Keyboard::kitty(DISAMBIGUATE).down(&raw, Ime::Ignore), kitty);
        }
    }

    #[test]
    fn programs_that_ask_for_every_key_get_it() {
        let mut keys = Keyboard::kitty(ALL_KEYS);
        assert_eq!(keys.types(&key(A, "a", 'a')), "\x1b[97u");
        assert_eq!(keys.types(&shift(key(A, "A", 'a'))), "\x1b[97;2u");
        assert_eq!(keys.types(&key(KEYPAD_1, "1", '1')), "\x1b[57400u");

        let mut keys = Keyboard::kitty(KittyFlags::ALL);
        assert_eq!(keys.types(&shift(key(A, "A", 'a'))), "\x1b[97:65;2;65u");
        assert_eq!(keys.types(&repeat(key(A, "a", 'a'))), "\x1b[97;1:2;97u");
        assert_eq!(keys.up(&key(A, "a", 'a')), "\x1b[97;1:3u");
    }

    #[test]
    fn modify_other_keys() {
        let mut keys = Keyboard::new(Options {
            modify_other_keys_state_2: true,
            ..Options::default()
        });
        assert_eq!(keys.types(&key(A, "a", 'a')), "a");
        assert_eq!(keys.types(&shift(key(A, "A", 'a'))), "\x1b[27;2;65~");
        assert_eq!(keys.types(&option(key(A, "\u{e5}", 'a'))), "\u{e5}");
        assert_eq!(
            keys.down(&ctrl(key(C, "c", 'c')), Ime::Ignore),
            "\x1b[27;5;99~"
        );
    }

    #[test]
    fn application_keypad() {
        let one = key(KEYPAD_1, "1", '1');
        assert_eq!(Keyboard::legacy().types(&one), "1");
        let mut keys = Keyboard::new(Options {
            keypad_key_application: true,
            ..Options::default()
        });
        assert_eq!(keys.types(&one), "\x1bOq");
    }

    #[test]
    fn releases_only_when_asked_and_only_after_a_press() {
        let a = key(A, "a", 'a');
        for mut keys in [Keyboard::legacy(), Keyboard::kitty(DISAMBIGUATE)] {
            keys.types(&a);
            assert_eq!(keys.up(&a), "");
        }
        let mut keys = Keyboard::kitty(EVENTS);
        assert_eq!(keys.types(&a), "a");
        assert_eq!(keys.types(&repeat(a.clone())), "a");
        assert_eq!(keys.up(&a), "\x1b[97;1:3u");
        // The press went to a shortcut or to another pane.
        assert_eq!(keys.up(&a), "");
    }

    #[test]
    fn dead_key() {
        for flags in [KittyFlags::DISABLED, DISAMBIGUATE, EVENTS, KittyFlags::ALL] {
            let mut keys = Keyboard::kitty(flags);
            let dead = option(key(E, "", 'e'));
            assert_eq!(keys.down(&dead, Ime::Mark("\u{b4}")), "");
            let e = key(E, "e", 'e');
            assert_eq!(keys.down(&e, Ime::Insert("\u{e9}")), "\u{e9}");
            // The composition used both keys.
            assert_eq!(keys.up(&dead) + &keys.up(&e), "");
            // A letter without an accent types both.
            keys.down(&dead, Ime::Mark("\u{b4}"));
            assert_eq!(
                keys.down(&key(C, "c", 'c'), Ime::Insert("\u{b4}c")),
                "\u{b4}c"
            );
        }
    }

    #[test]
    fn input_method() {
        for flags in [KittyFlags::DISABLED, DISAMBIGUATE, KittyFlags::ALL] {
            let mut keys = Keyboard::kitty(flags);
            let a = key(A, "a", 'a');
            let enter = key(ENTER, "", '\r');
            let backspace = key(BACKSPACE, "", '\x7f');

            // Japanese: Enter confirms, and isn't sent itself.
            assert_eq!(keys.down(&a, Ime::Mark("\u{3042}")), "");
            assert_eq!(keys.down(&enter, Ime::Insert("\u{3042}")), "\u{3042}");
            // Backspace only ends the composition.
            assert_eq!(keys.down(&a, Ime::Mark("\u{3042}")), "");
            assert_eq!(keys.down(&backspace, Ime::Mark("")), "");
            assert_ne!(keys.down(&backspace, Ime::Ignore), "");
            // Korean: the next syllable commits the last one.
            assert_eq!(keys.down(&a, Ime::Mark("\u{AC00}")), "");
            assert_eq!(
                keys.down(&a, Ime::CommitAndMark("\u{AC00}", "\u{3131}")),
                "\u{AC00}"
            );
        }
    }

    #[test]
    fn arrows_still_move_after_a_commit() {
        let mut keys = Keyboard::legacy();
        for (raw, moved) in [
            (key(RIGHT, "", '\u{F703}'), "\x1b[C"),
            (key(UP, "", '\u{F700}'), "\x1b[A"),
            (key(LEFT, "", '\u{F702}'), ""),
            (shift(key(LEFT, "", '\u{F702}')), "\x1b[1;2D"),
        ] {
            keys.down(&key(A, "a", 'a'), Ime::Mark("\u{AC00}"));
            assert_eq!(
                keys.down(&raw, Ime::Insert("\u{AC00}")),
                format!("\u{AC00}{moved}")
            );
        }
    }

    /// Half of an emoji from Unicode Hex Input arrives as empty text.
    #[test]
    fn half_a_character_sends_nothing() {
        let mut keys = Keyboard::kitty(DISAMBIGUATE);
        assert_eq!(keys.down(&option(key(C, "", 'c')), Ime::Insert("")), "");
    }

    #[test]
    fn command_keys_send_nothing() {
        let mut keys = Keyboard::kitty(KittyFlags::ALL);
        let raw = command(key(C, "c", 'c'));
        assert_eq!(keys.types(&raw), "");
        assert_eq!(keys.down(&raw, Ime::Ignore), "");
        assert_eq!(keys.up(&key(C, "c", 'c')), "");
    }

    #[test]
    fn modifier_keys() {
        let left = shift(key(SHIFT_LEFT, "", '\0'));
        let right = RawKeyEvent {
            shift_right: true,
            ..shift(key(SHIFT_RIGHT, "", '\0'))
        };
        assert_eq!(modifier_is_up(&left), Some(false));
        assert_eq!(modifier_is_up(&right), Some(false));
        assert_eq!(modifier_is_up(&key(SHIFT_LEFT, "", '\0')), Some(true));
        // Right Shift goes up while left Shift stays down.
        assert_eq!(
            modifier_is_up(&shift(key(SHIFT_RIGHT, "", '\0'))),
            Some(true)
        );
        assert_eq!(modifier_is_up(&key(A, "", '\0')), None);

        // Only programs that ask for every key hear about them.
        for flags in [KittyFlags::DISABLED, DISAMBIGUATE, EVENTS] {
            assert_eq!(Keyboard::kitty(flags).encode(&left), "");
        }
        let keys = Keyboard::kitty(KittyFlags::ALL);
        assert_eq!(keys.encode(&left), "\x1b[57441;2u");
        assert_eq!(
            keys.encode(&command(key(COMMAND_LEFT, "", '\0'))),
            "\x1b[57444;9u"
        );
    }

    #[test]
    fn text_of_control_characters_comes_from_the_key_without_control() {
        let unused = || -> String { panic!("not a control character") };
        assert_eq!(text_of_characters("a", false, unused), "a");
        assert_eq!(text_of_characters("\u{F700}", false, unused), "");
        assert_eq!(text_of_characters("\x03", false, || "c".into()), "c");
        assert_eq!(text_of_characters("\x1f", false, || "_".into()), "_");
        assert_eq!(text_of_characters("\r", false, || "\r".into()), "");
        // Ctrl+Option+F stays Alt, for example in Emacs.
        assert_eq!(text_of_characters("\x06", true, || "\u{192}".into()), "");
        let raw = ctrl(option(key(0x03, "", 'f')));
        let mut keys = Keyboard::new(Options {
            alt_esc_prefix: true,
            ..Options::default()
        });
        assert_eq!(keys.down(&raw, Ime::Ignore), "\x1b\x06");
    }
}
