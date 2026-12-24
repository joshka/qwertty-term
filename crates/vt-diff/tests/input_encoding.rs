//! Compare key, mouse, focus and paste encoding with libghostty-vt on random events.
//!
//! The space of events and options is large and cheap to cover, so this uses many random cases.
//! A failure lists the smallest cases for each protocol.

#![cfg(feature = "reference")]

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::ptr;

use qwertty_term_input::key::{self, KeyEvent};
use qwertty_term_input::key_encode::{self, KittyFlags};
use qwertty_term_input::key_mods::{Mods, OptionAsAlt};
use qwertty_term_input::mouse::{self, Button};
use qwertty_term_input::mouse_encode::{self, MouseEvent, MouseFormat, Padding, Pos, Size};
use qwertty_term_input::paste;
// Links the reference library, which the build script attaches to this crate.
use vt_diff as _;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Text {
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Position {
    x: f32,
    y: f32,
}

#[repr(C)]
struct MouseSize {
    size: usize,
    screen_width: u32,
    screen_height: u32,
    cell_width: u32,
    cell_height: u32,
    padding_top: u32,
    padding_bottom: u32,
    padding_right: u32,
    padding_left: u32,
}

// Declared in ghostty/vt/{key,mouse}/{event,encoder}.h, paste.h.
unsafe extern "C" {
    fn ghostty_key_event_new(allocator: *const c_void, event: *mut Handle) -> c_int;
    fn ghostty_key_event_free(event: Handle);
    fn ghostty_key_event_set_action(event: Handle, action: c_int) -> c_int;
    fn ghostty_key_event_set_key(event: Handle, key: c_int) -> c_int;
    fn ghostty_key_event_set_mods(event: Handle, mods: u16) -> c_int;
    fn ghostty_key_event_set_consumed_mods(event: Handle, mods: u16) -> c_int;
    fn ghostty_key_event_set_composing(event: Handle, composing: bool) -> c_int;
    fn ghostty_key_event_set_utf8(event: Handle, text: Text) -> c_int;
    fn ghostty_key_event_set_unshifted_codepoint(event: Handle, codepoint: u32) -> c_int;
    fn ghostty_key_encoder_new(allocator: *const c_void, encoder: *mut Handle) -> c_int;
    fn ghostty_key_encoder_free(encoder: Handle);
    fn ghostty_key_encoder_set(encoder: Handle, option: c_int, value: *const c_void) -> c_int;
    fn ghostty_key_encoder_encode(
        encoder: Handle,
        event: Handle,
        out: *mut u8,
        out_len: usize,
        written: *mut usize,
    ) -> c_int;
    fn ghostty_mouse_event_new(allocator: *const c_void, event: *mut Handle) -> c_int;
    fn ghostty_mouse_event_free(event: Handle);
    fn ghostty_mouse_event_set_action(event: Handle, action: c_int) -> c_int;
    fn ghostty_mouse_event_set_button(event: Handle, button: c_int) -> c_int;
    fn ghostty_mouse_event_clear_button(event: Handle) -> c_int;
    fn ghostty_mouse_event_set_mods(event: Handle, mods: u16) -> c_int;
    fn ghostty_mouse_event_set_position(event: Handle, position: Position) -> c_int;
    fn ghostty_mouse_encoder_new(allocator: *const c_void, encoder: *mut Handle) -> c_int;
    fn ghostty_mouse_encoder_free(encoder: Handle);
    fn ghostty_mouse_encoder_set(encoder: Handle, option: c_int, value: *const c_void) -> c_int;
    fn ghostty_mouse_encoder_encode(
        encoder: Handle,
        event: Handle,
        out: *mut u8,
        out_len: usize,
        written: *mut usize,
    ) -> c_int;
    fn ghostty_paste_is_safe(data: *const u8, len: usize) -> bool;
    fn ghostty_paste_encode(
        data: *mut u8,
        len: usize,
        bracketed: bool,
        out: *mut u8,
        out_len: usize,
        written: *mut usize,
    ) -> c_int;
}

/// xorshift64*, so that every run has the same cases.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % limit
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

fn ok(result: c_int) {
    assert_eq!(result, 0, "libghostty-vt refused an argument");
}

fn new(create: unsafe extern "C" fn(*const c_void, *mut Handle) -> c_int) -> Handle {
    let mut handle = ptr::null_mut();
    // SAFETY: a null allocator means the default one, and `handle` outlives the call.
    ok(unsafe { create(ptr::null(), &mut handle) });
    handle
}

/// Counts differences by kind and keeps the shortest few descriptions of each.
#[derive(Default)]
struct Report {
    differences: BTreeMap<&'static str, (usize, Vec<String>)>,
    written: usize,
}

impl Report {
    fn check(
        &mut self,
        kind: &'static str,
        ours: &[u8],
        theirs: &[u8],
        describe: impl Fn() -> String,
    ) {
        self.written += usize::from(!theirs.is_empty());
        if ours == theirs {
            return;
        }
        let (count, examples) = self.differences.entry(kind).or_default();
        *count += 1;
        examples.push(format!(
            "  {}\n    libghostty-vt: \"{}\"\n    qwertty-term:  \"{}\"\n",
            describe(),
            theirs.escape_ascii(),
            ours.escape_ascii()
        ));
        if examples.len() > 64 {
            examples.sort_by_key(String::len);
            examples.truncate(6);
        }
    }

    fn finish(mut self, cases: usize) {
        // Two encoders that both write nothing would agree and prove nothing.
        let written = self.written;
        assert!(
            written > cases / 4,
            "only {written} of {cases} cases wrote anything"
        );
        if self.differences.is_empty() {
            return;
        }
        let mut out = String::new();
        for (kind, (count, examples)) in &mut self.differences {
            examples.sort_by_key(String::len);
            examples.truncate(6);
            out += &format!(
                "\n{kind}: {count} of {cases} cases differ\n{}",
                examples.concat()
            );
        }
        panic!("{out}");
    }
}

fn random_key(random: &mut Random) -> (KeyEvent, key_encode::Options) {
    let index = random.below(key::ALL.len());
    let key = key::ALL[index];
    // Use few modifiers most of the time, as people do, and any combination sometimes.
    let mut mods = 0;
    for _ in 0..random.below(4) {
        mods |= 1 << random.below(10);
    }
    let mods = Mods::from_int(mods);
    let plain = key.codepoint().unwrap_or(0);
    let shifted = char::from_u32(plain).map(|c| c.to_ascii_uppercase());
    let text = match random.below(8) {
        0..=2 if plain != 0 => {
            let c = if mods.shift {
                shifted
            } else {
                char::from_u32(plain)
            };
            c.map(String::from).unwrap_or_default()
        }
        3 => random
            .pick(&[
                "é", "ф", "A", "!", "å", "日本", "\r", "\x7f", "\x1b", "\x03", "\t", " ",
            ])
            .to_string(),
        4 => char::from(random.below(128) as u8).to_string(),
        _ => String::new(),
    };
    let event = KeyEvent {
        action: random.pick(&[
            key::Action::Press,
            key::Action::Press,
            key::Action::Repeat,
            key::Action::Release,
        ]),
        key,
        mods,
        consumed_mods: if random.one_in(3) {
            Mods::from_int(mods.int() & random.below(16) as u16)
        } else {
            Mods::from_int(0)
        },
        composing: random.one_in(12),
        utf8: text,
        unshifted_codepoint: match random.below(6) {
            0 => 0,
            1 => random.pick(&['ф', 'é', '`', '=', 'z', '1']) as u32,
            _ => plain,
        },
    };
    let options = key_encode::Options {
        cursor_key_application: random.one_in(3),
        keypad_key_application: random.one_in(3),
        backarrow_key_mode: random.one_in(3),
        ignore_keypad_with_numlock: random.one_in(3),
        alt_esc_prefix: random.one_in(2),
        modify_other_keys_state_2: random.one_in(3),
        kitty_flags: KittyFlags::from_bits(if random.one_in(2) {
            random.below(32) as u8
        } else {
            0
        }),
        macos_option_as_alt: random.pick(&[
            OptionAsAlt::False,
            OptionAsAlt::True,
            OptionAsAlt::Left,
            OptionAsAlt::Right,
        ]),
    };
    (event, options)
}

fn reference_key(
    encoder: Handle,
    handle: Handle,
    event: &KeyEvent,
    options: &key_encode::Options,
) -> Vec<u8> {
    let index = key::ALL
        .iter()
        .position(|k| *k == event.key)
        .expect("a listed key");
    let flag = |option: c_int, value: &bool| {
        // SAFETY: these options read one bool.
        ok(unsafe { ghostty_key_encoder_set(encoder, option, ptr::from_ref(value).cast()) });
    };
    flag(1, &options.cursor_key_application);
    flag(2, &options.keypad_key_application);
    flag(3, &options.ignore_keypad_with_numlock);
    flag(4, &options.alt_esc_prefix);
    flag(5, &options.modify_other_keys_state_2);
    flag(8, &options.backarrow_key_mode);
    let kitty: u8 = options.kitty_flags.to_bits();
    let alt = options.macos_option_as_alt as c_int;
    let mut out = [0; 256];
    let mut written = 0;
    // SAFETY: the handles are live, option 6 reads a u8 and 7 a C enum, the text outlives the
    // encode call, and `out` is as long as stated.
    unsafe {
        ok(ghostty_key_encoder_set(
            encoder,
            6,
            ptr::from_ref(&kitty).cast(),
        ));
        ok(ghostty_key_encoder_set(
            encoder,
            7,
            ptr::from_ref(&alt).cast(),
        ));
        ok(ghostty_key_event_set_action(handle, event.action as c_int));
        ok(ghostty_key_event_set_key(handle, index as c_int));
        ok(ghostty_key_event_set_mods(handle, event.mods.int()));
        ok(ghostty_key_event_set_consumed_mods(
            handle,
            event.consumed_mods.int(),
        ));
        ok(ghostty_key_event_set_composing(handle, event.composing));
        let text = Text {
            ptr: event.utf8.as_ptr(),
            len: event.utf8.len(),
        };
        ok(ghostty_key_event_set_utf8(handle, text));
        ok(ghostty_key_event_set_unshifted_codepoint(
            handle,
            event.unshifted_codepoint,
        ));
        ok(ghostty_key_encoder_encode(
            encoder,
            handle,
            out.as_mut_ptr(),
            out.len(),
            &mut written,
        ));
    }
    out[..written].to_vec()
}

#[test]
fn keys_encode_the_same() {
    assert_eq!(
        key::ALL.len(),
        176,
        "the key list no longer matches GhosttyKey"
    );
    const CASES: usize = 1_000_000;
    let encoder = new(ghostty_key_encoder_new);
    let handle = new(ghostty_key_event_new);
    let mut random = Random(0x1_1_0);
    let mut report = Report::default();
    for _ in 0..CASES {
        let (event, options) = random_key(&mut random);
        let theirs = reference_key(encoder, handle, &event, &options);
        let ours = key_encode::encode(&event, &options);
        let kind = match (
            options.kitty_flags.to_bits(),
            options.modify_other_keys_state_2,
        ) {
            (0, false) => "legacy keys",
            (0, true) => "legacy keys with modifyOtherKeys",
            _ => "kitty keys",
        };
        report.check(kind, &ours, &theirs, || {
            format!(
                "{:?} {:?} mods={:#x} consumed={:#x} text={:?} unshifted={:?}{}\n    {options:?}",
                event.action,
                event.key,
                event.mods.int(),
                event.consumed_mods.int(),
                event.utf8,
                char::from_u32(event.unshifted_codepoint),
                if event.composing { " composing" } else { "" },
            )
        });
    }
    // SAFETY: both were created above and are not used again.
    unsafe {
        ghostty_key_event_free(handle);
        ghostty_key_encoder_free(encoder);
    }
    report.finish(CASES);
}

const BUTTONS: [Button; 12] = [
    Button::Unknown,
    Button::Left,
    Button::Right,
    Button::Middle,
    Button::Four,
    Button::Five,
    Button::Six,
    Button::Seven,
    Button::Eight,
    Button::Nine,
    Button::Ten,
    Button::Eleven,
];

/// Each case is a short run of events, because motion depends on the last reported cell.
#[test]
fn mouse_events_encode_the_same() {
    const CASES: usize = 100_000;
    let handle = new(ghostty_mouse_event_new);
    let mut random = Random(0x1_1_1);
    let mut report = Report::default();
    for _ in 0..CASES {
        let encoder = new(ghostty_mouse_encoder_new);
        let cell = (1 + random.below(20) as u32, 1 + random.below(40) as u32);
        let grid = random.pick(&[(1, 1), (80, 24), (300, 100), (3000, 10)]);
        let mut padding = [0; 4];
        if random.one_in(2) {
            padding = padding.map(|_| random.below(30) as u32);
        }
        let [top, bottom, right, left] = padding;
        let screen = (
            cell.0 * grid.0 + left + right + random.below(3) as u32,
            cell.1 * grid.1 + top + bottom,
        );
        let options = mouse_encode::Options {
            event: random.pick(&[
                MouseEvent::None,
                MouseEvent::X10,
                MouseEvent::Normal,
                MouseEvent::Button,
                MouseEvent::Any,
            ]),
            format: random.pick(&[
                MouseFormat::X10,
                MouseFormat::Utf8,
                MouseFormat::Sgr,
                MouseFormat::Urxvt,
                MouseFormat::SgrPixels,
            ]),
            size: Size {
                screen_width: screen.0.into(),
                screen_height: screen.1.into(),
                cell_width: cell.0.into(),
                cell_height: cell.1.into(),
                padding: Padding {
                    top: top.into(),
                    bottom: bottom.into(),
                    right: right.into(),
                    left: left.into(),
                },
            },
            any_button_pressed: random.one_in(2),
        };
        let size = MouseSize {
            size: size_of::<MouseSize>(),
            screen_width: screen.0,
            screen_height: screen.1,
            cell_width: cell.0,
            cell_height: cell.1,
            padding_top: top,
            padding_bottom: bottom,
            padding_right: right,
            padding_left: left,
        };
        let (event_mode, format) = (options.event as c_int, options.format as c_int);
        // SAFETY: each option reads the type passed here.
        unsafe {
            ok(ghostty_mouse_encoder_set(
                encoder,
                1,
                ptr::from_ref(&event_mode).cast(),
            ));
            ok(ghostty_mouse_encoder_set(
                encoder,
                2,
                ptr::from_ref(&format).cast(),
            ));
            ok(ghostty_mouse_encoder_set(
                encoder,
                3,
                ptr::from_ref(&size).cast(),
            ));
            let any = options.any_button_pressed;
            ok(ghostty_mouse_encoder_set(
                encoder,
                4,
                ptr::from_ref(&any).cast(),
            ));
            ok(ghostty_mouse_encoder_set(
                encoder,
                5,
                ptr::from_ref(&true).cast(),
            ));
        }
        let mut last_cell = None;
        for _ in 0..4 {
            let along = |random: &mut Random, length: u32| match random.below(8) {
                0 => -(random.below(20) as f32) - 0.5,
                1 => length as f32 + random.below(20) as f32,
                _ => random.below(length as usize * 2) as f32 / 2.0,
            };
            let event = mouse_encode::Event {
                action: random.pick(&[
                    mouse::Action::Press,
                    mouse::Action::Release,
                    mouse::Action::Motion,
                    mouse::Action::Motion,
                ]),
                button: (!random.one_in(4)).then(|| random.pick(&BUTTONS)),
                mods: Mods::from_int(random.below(64) as u16),
                pos: Pos {
                    x: along(&mut random, screen.0),
                    y: along(&mut random, screen.1),
                },
            };
            let mut out = [0; 64];
            let mut written = 0;
            // SAFETY: the handles are live and `out` is as long as stated.
            unsafe {
                ok(ghostty_mouse_event_set_action(
                    handle,
                    event.action as c_int,
                ));
                ok(match event.button {
                    Some(button) => ghostty_mouse_event_set_button(handle, button as c_int),
                    None => ghostty_mouse_event_clear_button(handle),
                });
                ok(ghostty_mouse_event_set_mods(handle, event.mods.int()));
                let position = Position {
                    x: event.pos.x,
                    y: event.pos.y,
                };
                ok(ghostty_mouse_event_set_position(handle, position));
                ok(ghostty_mouse_encoder_encode(
                    encoder,
                    handle,
                    out.as_mut_ptr(),
                    out.len(),
                    &mut written,
                ));
            }
            let ours = mouse_encode::encode(event, &options, &mut last_cell);
            report.check("mouse", &ours, &out[..written], || {
                format!("{event:?}\n    {options:?} last={last_cell:?}")
            });
        }
        // SAFETY: created above and not used again.
        unsafe { ghostty_mouse_encoder_free(encoder) };
    }
    // SAFETY: created above and not used again.
    unsafe { ghostty_mouse_event_free(handle) };
    report.finish(CASES);
}

#[test]
fn pastes_encode_the_same() {
    const CASES: usize = 200_000;
    let pieces = [
        "a",
        " ",
        "é",
        "日",
        "\n",
        "\r",
        "\r\n",
        "\t",
        "\0",
        "\x1b",
        "\x1b[200~",
        "\x1b[201~",
        "\x7f",
        "\x03",
        "\x08",
        "\x0b",
        "\x1a",
        "\u{85}",
        "\u{9b}",
    ];
    let mut random = Random(0x1_1_2);
    let mut report = Report::default();
    for _ in 0..CASES {
        let mut text = String::new();
        for _ in 0..random.below(6) {
            text += random.pick(&pieces);
        }
        let bracketed = random.one_in(2);
        let mut input = text.clone().into_bytes();
        let mut out = [0; 256];
        let mut written = 0;
        // SAFETY: the reference may change `input` in place, and both buffers are as long as
        // stated.
        let safe = unsafe {
            let safe = ghostty_paste_is_safe(input.as_ptr(), input.len());
            ok(ghostty_paste_encode(
                input.as_mut_ptr(),
                input.len(),
                bracketed,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            ));
            safe
        };
        let (prefix, body, suffix) = paste::encode(&text, paste::Options { bracketed });
        let ours = prefix + &body + &suffix;
        let describe = || format!("{text:?} bracketed={bracketed}");
        report.check("paste", ours.as_bytes(), &out[..written], describe);
        let verdict = |safe: bool| if safe { "safe" } else { "unsafe" };
        let ours = verdict(paste::is_safe(text.as_bytes()));
        report.check(
            "paste safety",
            ours.as_bytes(),
            verdict(safe).as_bytes(),
            describe,
        );
    }
    report.finish(CASES);
}
