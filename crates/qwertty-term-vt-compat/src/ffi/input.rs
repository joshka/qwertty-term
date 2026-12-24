//! Key and mouse events and their encoders, on `qwertty-term-input`.
//!
//! Ports `src/terminal/c/{key_event,key_encode,mouse_event,mouse_encode}.zig` at `vt-1.1.0`.

use super::support::{fill, free_handle, new_handle, setting};
use super::terminal::terminal_ref;
use super::*;
use core::ffi::c_void;
use qwertty_term_input::key::{self, Action as EngineKeyAction, KeyEvent as EngineKeyEvent};
use qwertty_term_input::key_encode::{self, KittyFlags};
use qwertty_term_input::key_mods::{Mods as EngineMods, OptionAsAlt as EngineOptionAsAlt};
use qwertty_term_input::mouse::{Action as EngineMouseAction, Button};
use qwertty_term_input::mouse_encode::{
    self, MouseEvent as Tracking, MouseFormat as EngineMouseFormat, Pos,
};
use qwertty_term_vt::modes::Mode as EngineMode;
use qwertty_term_vt::terminal as vt;

/// Look a C enum value up in a table ordered by that value.
fn pick<T: Copy>(table: &[T], value: core::ffi::c_int) -> Option<T> {
    table.get(usize::try_from(value).ok()?).copied()
}

/// Find the C value of an entry in such a table.
fn index<T: PartialEq>(table: &[T], value: &T) -> core::ffi::c_int {
    let i = table.iter().position(|v| v == value).unwrap_or_default();
    i32::try_from(i).unwrap_or_default()
}

const KEY_ACTIONS: [EngineKeyAction; 3] = [
    EngineKeyAction::Release,
    EngineKeyAction::Press,
    EngineKeyAction::Repeat,
];
const MOUSE_ACTIONS: [EngineMouseAction; 3] = [
    EngineMouseAction::Press,
    EngineMouseAction::Release,
    EngineMouseAction::Motion,
];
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
const TRACKING: [Tracking; 5] = [
    Tracking::None,
    Tracking::X10,
    Tracking::Normal,
    Tracking::Button,
    Tracking::Any,
];
const FORMATS: [EngineMouseFormat; 5] = [
    EngineMouseFormat::X10,
    EngineMouseFormat::Utf8,
    EngineMouseFormat::Sgr,
    EngineMouseFormat::Urxvt,
    EngineMouseFormat::SgrPixels,
];
const OPTION_AS_ALT: [EngineOptionAsAlt; 4] = [
    EngineOptionAsAlt::False,
    EngineOptionAsAlt::True,
    EngineOptionAsAlt::Left,
    EngineOptionAsAlt::Right,
];

// The engine lists its keys in the C order, so a key's index is its C value.
const _: () = assert!(key::ALL.len() == Key::PASTE as usize + 1);

// Key events

struct EventState {
    event: EngineKeyEvent,
    /// The text exactly as the caller gave it, which `utf8` returns.
    text: String,
    win32: KeyEventWin32,
}

/// # Safety
///
/// `event` must be null or a live handle that nothing else is using.
unsafe fn key_event<'a>(event: KeyEvent) -> Option<&'a mut EventState> {
    // SAFETY: Handles come from `ghostty_key_event_new`.
    unsafe { event.cast::<EventState>().as_mut() }
}

const EMPTY: String = String {
    ptr: c"".as_ptr().cast(),
    len: 0,
};

const NO_WIN32: KeyEventWin32 = KeyEventWin32 {
    virtual_key: 0,
    scan_code: 0,
    extended: false,
    has_unicode_char: false,
    unicode_char: 0,
};

pub unsafe extern "C" fn ghostty_key_event_new(
    _allocator: *const Allocator,
    event: *mut KeyEvent,
) -> Result::Type {
    let state = EventState {
        event: EngineKeyEvent::default(),
        text: EMPTY,
        win32: NO_WIN32,
    };
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(event, state) }
}

pub unsafe extern "C" fn ghostty_key_event_free(event: KeyEvent) {
    // SAFETY: Upheld by the caller.
    unsafe { free_handle::<EventState, _>(event) };
}

/// Define a setter that updates a live event and reports `INVALID_VALUE` without one.
macro_rules! event_set {
    ($name:ident, $get:ident, $handle:ty, |$state:ident, $value:ident: $ty:ty| $body:expr) => {
        pub unsafe extern "C" fn $name(event: $handle, $value: $ty) -> Result::Type {
            // SAFETY: Upheld by the caller.
            let Some($state) = (unsafe { $get(event) }) else {
                return Result::INVALID_VALUE;
            };
            let set: Option<()> = (|| {
                $body;
                Some(())
            })();
            match set {
                Some(()) => Result::SUCCESS,
                None => Result::INVALID_VALUE,
            }
        }
    };
}

/// Define a getter with the value to return for a null event.
macro_rules! event_get {
    ($name:ident, $get:ident, $handle:ty, $ty:ty, $default:expr, |$state:ident| $body:expr) => {
        pub unsafe extern "C" fn $name(event: $handle) -> $ty {
            // SAFETY: Upheld by the caller.
            match unsafe { $get(event) } {
                Some($state) => $body,
                None => $default,
            }
        }
    };
}

event_set!(
    ghostty_key_event_set_action,
    key_event,
    KeyEvent,
    |s, action: KeyAction::Type| {
        s.event.action = pick(&KEY_ACTIONS, action)?;
    }
);
event_get!(
    ghostty_key_event_get_action,
    key_event,
    KeyEvent,
    KeyAction::Type,
    KeyAction::RELEASE,
    |s| index(&KEY_ACTIONS, &s.event.action)
);
event_set!(
    ghostty_key_event_set_key,
    key_event,
    KeyEvent,
    |s, key: Key::Type| {
        s.event.key = pick(key::ALL, key)?;
    }
);
event_get!(
    ghostty_key_event_get_key,
    key_event,
    KeyEvent,
    Key::Type,
    Key::UNIDENTIFIED,
    |s| index(key::ALL, &s.event.key)
);
event_set!(
    ghostty_key_event_set_mods,
    key_event,
    KeyEvent,
    |s, mods: Mods| {
        s.event.mods = EngineMods::from_int(mods);
    }
);
event_get!(
    ghostty_key_event_get_mods,
    key_event,
    KeyEvent,
    Mods,
    0,
    |s| s.event.mods.int()
);
event_set!(
    ghostty_key_event_set_consumed_mods,
    key_event,
    KeyEvent,
    |s, consumed_mods: Mods| {
        s.event.consumed_mods = EngineMods::from_int(consumed_mods);
    }
);
event_get!(
    ghostty_key_event_get_consumed_mods,
    key_event,
    KeyEvent,
    Mods,
    0,
    |s| { s.event.consumed_mods.int() }
);
event_set!(
    ghostty_key_event_set_composing,
    key_event,
    KeyEvent,
    |s, composing: bool| {
        s.event.composing = composing;
    }
);
event_get!(
    ghostty_key_event_get_composing,
    key_event,
    KeyEvent,
    bool,
    false,
    |s| { s.event.composing }
);
event_set!(
    ghostty_key_event_set_utf8,
    key_event,
    KeyEvent,
    |s, utf8: String| {
        s.text = if utf8.len == 0 { EMPTY } else { utf8 };
        // SAFETY: The caller keeps the text alive while the event refers to it.
        let bytes = unsafe { s.text.to_bytes() };
        s.event.utf8 = std::string::String::from_utf8_lossy(bytes).into_owned();
    }
);
event_get!(
    ghostty_key_event_get_utf8,
    key_event,
    KeyEvent,
    String,
    EMPTY,
    |s| s.text
);
event_set!(
    ghostty_key_event_set_unshifted_codepoint,
    key_event,
    KeyEvent,
    |s, codepoint: u32| {
        // The C library stores a u21.
        s.event.unshifted_codepoint = codepoint & 0x1f_ffff;
    }
);
event_get!(
    ghostty_key_event_get_unshifted_codepoint,
    key_event,
    KeyEvent,
    u32,
    0,
    |s| { s.event.unshifted_codepoint }
);
event_set!(
    ghostty_key_event_set_win32,
    key_event,
    KeyEvent,
    |s, win32: KeyEventWin32| {
        if win32.virtual_key > 0xff || win32.scan_code > 0xff {
            return None;
        }
        s.win32 = win32;
    }
);
event_get!(
    ghostty_key_event_get_win32,
    key_event,
    KeyEvent,
    KeyEventWin32,
    NO_WIN32,
    |s| s.win32
);

// Key encoder

/// # Safety
///
/// `encoder` must be null or a live handle that nothing else is using.
unsafe fn key_encoder<'a>(encoder: KeyEncoder) -> Option<&'a mut key_encode::Options> {
    // SAFETY: Handles come from `ghostty_key_encoder_new`.
    unsafe { encoder.cast::<key_encode::Options>().as_mut() }
}

pub unsafe extern "C" fn ghostty_key_encoder_new(
    _allocator: *const Allocator,
    encoder: *mut KeyEncoder,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(encoder, key_encode::Options::default()) }
}

pub unsafe extern "C" fn ghostty_key_encoder_free(encoder: KeyEncoder) {
    // SAFETY: Upheld by the caller.
    unsafe { free_handle::<key_encode::Options, _>(encoder) };
}

pub unsafe extern "C" fn ghostty_key_encoder_set(
    encoder: KeyEncoder,
    option: KeyEncoderOption::Type,
    value: *const c_void,
) -> Result::Type {
    use KeyEncoderOption as O;
    if option == O::INVALID {
        return Result::INVALID_VALUE;
    }
    // The engine has no Win32 input encoding yet.
    if !(O::INVALID..O::WIN32_INPUT).contains(&option) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Upheld by the caller.
    let Some(opts) = (unsafe { key_encoder(encoder) }) else {
        return Result::INVALID_VALUE;
    };
    // SAFETY: Each option documents the type its value points to.
    let flag = || unsafe { setting::<bool>(value) }.unwrap_or(false);
    match option {
        O::CURSOR_KEY_APPLICATION => opts.cursor_key_application = flag(),
        O::KEYPAD_KEY_APPLICATION => opts.keypad_key_application = flag(),
        O::IGNORE_KEYPAD_WITH_NUMLOCK => opts.ignore_keypad_with_numlock = flag(),
        O::ALT_ESC_PREFIX => opts.alt_esc_prefix = flag(),
        O::MODIFY_OTHER_KEYS_STATE_2 => opts.modify_other_keys_state_2 = flag(),
        O::BACKARROW_KEY_MODE => opts.backarrow_key_mode = flag(),
        O::KITTY_FLAGS => {
            // SAFETY: This option points to a `u8`.
            let bits = unsafe { setting::<u8>(value) }.unwrap_or(0);
            opts.kitty_flags = KittyFlags::from_bits(bits);
        }
        _ => {
            // SAFETY: This option points to an `OptionAsAlt`.
            let raw = unsafe { setting(value) }.unwrap_or(OptionAsAlt::FALSE);
            let Some(alt) = pick(&OPTION_AS_ALT, raw) else {
                return Result::INVALID_VALUE;
            };
            opts.macos_option_as_alt = alt;
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_key_encoder_set_from_terminal(
    encoder: KeyEncoder,
    terminal: Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(opts), Some(t)) = (unsafe { (key_encoder(encoder), terminal_ref(terminal)) }) else {
        return Result::INVALID_VALUE;
    };
    *opts = key_encode::Options {
        alt_esc_prefix: t.modes.get(EngineMode::AltEscPrefix),
        cursor_key_application: t.modes.get(EngineMode::CursorKeys),
        keypad_key_application: t.modes.get(EngineMode::KeypadKeys),
        backarrow_key_mode: t.modes.get(EngineMode::BackarrowKeyMode),
        ignore_keypad_with_numlock: t.modes.get(EngineMode::IgnoreKeypadWithNumlock),
        modify_other_keys_state_2: t.flags.modify_other_keys_2,
        kitty_flags: KittyFlags::from_bits(t.screen().kitty_keyboard.current().int()),
        macos_option_as_alt: EngineOptionAsAlt::False,
    };
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_key_encoder_encode(
    encoder: KeyEncoder,
    event: KeyEvent,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(opts), Some(event)) = (unsafe { (key_encoder(encoder), key_event(event)) }) else {
        return Result::INVALID_VALUE;
    };
    // SAFETY: Upheld by the caller.
    unsafe {
        fill(
            &key_encode::encode(&event.event, opts),
            buf,
            buf_len,
            out_written,
        )
    }
}

// Mouse events

/// # Safety
///
/// `event` must be null or a live handle that nothing else is using.
unsafe fn mouse_event<'a>(event: MouseEvent) -> Option<&'a mut mouse_encode::Event> {
    // SAFETY: Handles come from `ghostty_mouse_event_new`.
    unsafe { event.cast::<mouse_encode::Event>().as_mut() }
}

pub unsafe extern "C" fn ghostty_mouse_event_new(
    _allocator: *const Allocator,
    event: *mut MouseEvent,
) -> Result::Type {
    let state = mouse_encode::Event {
        action: EngineMouseAction::Press,
        button: None,
        mods: EngineMods::default(),
        pos: Pos::default(),
    };
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(event, state) }
}

pub unsafe extern "C" fn ghostty_mouse_event_free(event: MouseEvent) {
    // SAFETY: Upheld by the caller.
    unsafe { free_handle::<mouse_encode::Event, _>(event) };
}

event_set!(
    ghostty_mouse_event_set_action,
    mouse_event,
    MouseEvent,
    |s, action: MouseAction::Type| s.action = pick(&MOUSE_ACTIONS, action)?
);
event_get!(
    ghostty_mouse_event_get_action,
    mouse_event,
    MouseEvent,
    MouseAction::Type,
    MouseAction::PRESS,
    |s| index(&MOUSE_ACTIONS, &s.action)
);
event_set!(
    ghostty_mouse_event_set_button,
    mouse_event,
    MouseEvent,
    |s, button: MouseButton::Type| s.button = Some(pick(&BUTTONS, button)?)
);
event_set!(
    ghostty_mouse_event_set_mods,
    mouse_event,
    MouseEvent,
    |s, mods: Mods| {
        s.mods = EngineMods::from_int(mods);
    }
);
event_get!(
    ghostty_mouse_event_get_mods,
    mouse_event,
    MouseEvent,
    Mods,
    0,
    |s| s.mods.int()
);
event_set!(
    ghostty_mouse_event_set_position,
    mouse_event,
    MouseEvent,
    |s, position: MousePosition| {
        s.pos = Pos {
            x: position.x,
            y: position.y,
        };
    }
);
event_get!(
    ghostty_mouse_event_get_position,
    mouse_event,
    MouseEvent,
    MousePosition,
    MousePosition { x: 0.0, y: 0.0 },
    |s| MousePosition {
        x: s.pos.x,
        y: s.pos.y,
    }
);

pub unsafe extern "C" fn ghostty_mouse_event_clear_button(event: MouseEvent) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(event) = (unsafe { mouse_event(event) }) else {
        return Result::INVALID_VALUE;
    };
    event.button = None;
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_mouse_event_get_button(
    event: MouseEvent,
    out_button: *mut MouseButton::Type,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(event) = (unsafe { mouse_event(event) }) else {
        return Result::INVALID_VALUE;
    };
    if out_button.is_null() {
        return Result::INVALID_VALUE;
    }
    let Some(button) = event.button else {
        return Result::NO_VALUE;
    };
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { out_button.write(index(&BUTTONS, &button)) };
    Result::SUCCESS
}

// Mouse encoder

struct MouseEncoderState {
    event: Tracking,
    format: EngineMouseFormat,
    size: mouse_encode::Size,
    any_button_pressed: bool,
    track_last_cell: bool,
    last_cell: Option<(i64, i64)>,
}

impl MouseEncoderState {
    /// Store a value that moves the reported cell, forgetting the last one if it changed.
    fn change<T: PartialEq>(field: &mut T, value: T, last_cell: &mut Option<(i64, i64)>) {
        if *field != value {
            *last_cell = None;
        }
        *field = value;
    }
}

const DEFAULT_SIZE: mouse_encode::Size = mouse_encode::Size {
    screen_width: 1.0,
    screen_height: 1.0,
    cell_width: 1.0,
    cell_height: 1.0,
    padding: mouse_encode::Padding {
        top: 0.0,
        bottom: 0.0,
        right: 0.0,
        left: 0.0,
    },
};

/// # Safety
///
/// `encoder` must be null or a live handle that nothing else is using.
unsafe fn mouse_encoder<'a>(encoder: MouseEncoder) -> Option<&'a mut MouseEncoderState> {
    // SAFETY: Handles come from `ghostty_mouse_encoder_new`.
    unsafe { encoder.cast::<MouseEncoderState>().as_mut() }
}

pub unsafe extern "C" fn ghostty_mouse_encoder_new(
    _allocator: *const Allocator,
    encoder: *mut MouseEncoder,
) -> Result::Type {
    let state = MouseEncoderState {
        event: Tracking::None,
        format: EngineMouseFormat::X10,
        size: DEFAULT_SIZE,
        any_button_pressed: false,
        track_last_cell: false,
        last_cell: None,
    };
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(encoder, state) }
}

pub unsafe extern "C" fn ghostty_mouse_encoder_free(encoder: MouseEncoder) {
    // SAFETY: Upheld by the caller.
    unsafe { free_handle::<MouseEncoderState, _>(encoder) };
}

pub unsafe extern "C" fn ghostty_mouse_encoder_set(
    encoder: MouseEncoder,
    option: MouseEncoderOption::Type,
    value: *const c_void,
) -> Result::Type {
    use MouseEncoderOption as O;
    if option == O::INVALID {
        return Result::INVALID_VALUE;
    }
    if !(O::INVALID..=O::TRACK_LAST_CELL).contains(&option) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Upheld by the caller.
    let Some(s) = (unsafe { mouse_encoder(encoder) }) else {
        return Result::INVALID_VALUE;
    };
    let last = &mut s.last_cell;
    match option {
        O::EVENT => {
            // SAFETY: This option points to a tracking mode.
            let raw = unsafe { setting(value) }.unwrap_or(MouseTrackingMode::NONE);
            let Some(event) = pick(&TRACKING, raw) else {
                return Result::INVALID_VALUE;
            };
            MouseEncoderState::change(&mut s.event, event, last);
        }
        O::FORMAT => {
            // SAFETY: This option points to a mouse format.
            let raw = unsafe { setting(value) }.unwrap_or(MouseFormat::X10);
            let Some(format) = pick(&FORMATS, raw) else {
                return Result::INVALID_VALUE;
            };
            MouseEncoderState::change(&mut s.format, format, last);
        }
        O::SIZE => {
            // SAFETY: This option points to a size struct built with this crate's definition.
            let size = match unsafe { setting::<MouseEncoderSize>(value) } {
                None => DEFAULT_SIZE,
                Some(size) => {
                    let sized = support::sized_ok::<MouseEncoderSize>(size.size);
                    if !sized || size.cell_width == 0 || size.cell_height == 0 {
                        return Result::INVALID_VALUE;
                    }
                    mouse_encode::Size {
                        screen_width: size.screen_width.into(),
                        screen_height: size.screen_height.into(),
                        cell_width: size.cell_width.into(),
                        cell_height: size.cell_height.into(),
                        padding: mouse_encode::Padding {
                            top: size.padding_top.into(),
                            bottom: size.padding_bottom.into(),
                            right: size.padding_right.into(),
                            left: size.padding_left.into(),
                        },
                    }
                }
            };
            MouseEncoderState::change(&mut s.size, size, last);
        }
        O::ANY_BUTTON_PRESSED => {
            // SAFETY: This option points to a bool.
            s.any_button_pressed = unsafe { setting(value) }.unwrap_or(false);
        }
        _ => {
            // SAFETY: This option points to a bool.
            s.track_last_cell = unsafe { setting(value) }.unwrap_or(false);
            if !s.track_last_cell {
                *last = None;
            }
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_mouse_encoder_set_from_terminal(
    encoder: MouseEncoder,
    terminal: Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(s), Some(t)) = (unsafe { (mouse_encoder(encoder), terminal_ref(terminal)) }) else {
        return Result::INVALID_VALUE;
    };
    let event = match t.flags.mouse_event {
        vt::MouseEvent::None => Tracking::None,
        vt::MouseEvent::X10 => Tracking::X10,
        vt::MouseEvent::Normal => Tracking::Normal,
        vt::MouseEvent::Button => Tracking::Button,
        vt::MouseEvent::Any => Tracking::Any,
    };
    let format = match t.flags.mouse_format {
        vt::MouseFormat::X10 => EngineMouseFormat::X10,
        vt::MouseFormat::Utf8 => EngineMouseFormat::Utf8,
        vt::MouseFormat::Sgr => EngineMouseFormat::Sgr,
        vt::MouseFormat::Urxvt => EngineMouseFormat::Urxvt,
        vt::MouseFormat::SgrPixels => EngineMouseFormat::SgrPixels,
    };
    MouseEncoderState::change(&mut s.event, event, &mut s.last_cell);
    MouseEncoderState::change(&mut s.format, format, &mut s.last_cell);
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_mouse_encoder_reset(encoder: MouseEncoder) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(s) = (unsafe { mouse_encoder(encoder) }) else {
        return Result::INVALID_VALUE;
    };
    s.last_cell = None;
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_mouse_encoder_encode(
    encoder: MouseEncoder,
    event: MouseEvent,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(s), Some(event)) = (unsafe { (mouse_encoder(encoder), mouse_event(event)) }) else {
        return Result::INVALID_VALUE;
    };
    let opts = mouse_encode::Options {
        event: s.event,
        format: s.format,
        size: s.size,
        any_button_pressed: s.any_button_pressed,
    };
    let mut last = s.last_cell.filter(|_| s.track_last_cell);
    let bytes = mouse_encode::encode(*event, &opts, &mut last);
    // SAFETY: Upheld by the caller.
    let result = unsafe { fill(&bytes, buf, buf_len, out_written) };
    // A caller that gets `OUT_OF_SPACE` encodes the same event again.
    if s.track_last_cell && result == Result::SUCCESS {
        s.last_cell = last;
    }
    result
}
