//! libghostty-vt's key, mouse and paste encoders, taking the Rust encoders' types.

use std::ffi::{c_int, c_void};
use std::ptr;

use qwertty_term_input::key::{self, KeyEvent};
use qwertty_term_input::{key_encode, mouse_encode};

type Handle = *mut c_void;

#[repr(C)]
struct Text {
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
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
    fn ghostty_key_encoder_set_from_terminal(encoder: Handle, terminal: Handle) -> c_int;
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
    fn ghostty_mouse_encoder_set_from_terminal(encoder: Handle, terminal: Handle) -> c_int;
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

fn ok(result: c_int) {
    assert_eq!(result, 0, "libghostty-vt refused an argument");
}

fn new(create: unsafe extern "C" fn(*const c_void, *mut Handle) -> c_int) -> Handle {
    let mut handle = ptr::null_mut();
    // SAFETY: a null allocator means the default one, and `handle` outlives the call.
    ok(unsafe { create(ptr::null(), &mut handle) });
    handle
}

/// The reference's key encoder.
pub struct KeyEncoder {
    encoder: Handle,
    event: Handle,
}

impl Default for KeyEncoder {
    fn default() -> Self {
        Self {
            encoder: new(ghostty_key_encoder_new),
            event: new(ghostty_key_event_new),
        }
    }
}

impl Drop for KeyEncoder {
    fn drop(&mut self) {
        // SAFETY: both are live and not used again.
        unsafe {
            ghostty_key_event_free(self.event);
            ghostty_key_encoder_free(self.encoder);
        }
    }
}

impl KeyEncoder {
    /// Set every option.
    pub fn set(&mut self, options: &key_encode::Options) {
        let flag = |option: c_int, value: &bool| {
            // SAFETY: these options read one bool.
            ok(unsafe {
                ghostty_key_encoder_set(self.encoder, option, ptr::from_ref(value).cast())
            });
        };
        flag(1, &options.cursor_key_application);
        flag(2, &options.keypad_key_application);
        flag(3, &options.ignore_keypad_with_numlock);
        flag(4, &options.alt_esc_prefix);
        flag(5, &options.modify_other_keys_state_2);
        flag(8, &options.backarrow_key_mode);
        let kitty: u8 = options.kitty_flags.to_bits();
        let alt = options.macos_option_as_alt as c_int;
        // SAFETY: option 6 reads a u8 and 7 a C enum.
        unsafe {
            ok(ghostty_key_encoder_set(
                self.encoder,
                6,
                ptr::from_ref(&kitty).cast(),
            ));
            ok(ghostty_key_encoder_set(
                self.encoder,
                7,
                ptr::from_ref(&alt).cast(),
            ));
        }
    }

    /// Take the options from a terminal, as an embedder does.
    pub(crate) fn set_from_terminal(&mut self, terminal: Handle) {
        // SAFETY: both handles are live.
        ok(unsafe { ghostty_key_encoder_set_from_terminal(self.encoder, terminal) });
    }

    /// Encode one event.
    pub fn encode(&mut self, event: &KeyEvent) -> Vec<u8> {
        let index = key::ALL
            .iter()
            .position(|k| *k == event.key)
            .expect("a listed key");
        let handle = self.event;
        let mut out = [0; 256];
        let mut written = 0;
        // SAFETY: the handles are live, the text outlives the encode call, and `out` is as long as
        // stated.
        unsafe {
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
                self.encoder,
                handle,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            ));
        }
        out[..written].to_vec()
    }
}

/// The reference's mouse encoder, which leaves out motion within a cell.
pub struct MouseEncoder {
    encoder: Handle,
    event: Handle,
}

impl Default for MouseEncoder {
    fn default() -> Self {
        let encoder = new(ghostty_mouse_encoder_new);
        // SAFETY: option 5 reads one bool.
        ok(unsafe { ghostty_mouse_encoder_set(encoder, 5, ptr::from_ref(&true).cast()) });
        Self {
            encoder,
            event: new(ghostty_mouse_event_new),
        }
    }
}

impl Drop for MouseEncoder {
    fn drop(&mut self) {
        // SAFETY: both are live and not used again.
        unsafe {
            ghostty_mouse_event_free(self.event);
            ghostty_mouse_encoder_free(self.encoder);
        }
    }
}

impl MouseEncoder {
    /// Set every option.
    pub fn set(&mut self, options: &mouse_encode::Options) {
        let (event, format) = (options.event as c_int, options.format as c_int);
        // SAFETY: these options read a C enum.
        unsafe {
            ok(ghostty_mouse_encoder_set(
                self.encoder,
                1,
                ptr::from_ref(&event).cast(),
            ));
            ok(ghostty_mouse_encoder_set(
                self.encoder,
                2,
                ptr::from_ref(&format).cast(),
            ));
        }
        self.set_view(options);
    }

    /// Set the options that do not come from a terminal: the size and whether a button is held.
    fn set_view(&mut self, options: &mouse_encode::Options) {
        let from = &options.size;
        let size = MouseSize {
            size: size_of::<MouseSize>(),
            screen_width: from.screen_width as u32,
            screen_height: from.screen_height as u32,
            cell_width: from.cell_width as u32,
            cell_height: from.cell_height as u32,
            padding_top: from.padding.top as u32,
            padding_bottom: from.padding.bottom as u32,
            padding_right: from.padding.right as u32,
            padding_left: from.padding.left as u32,
        };
        // SAFETY: option 3 reads the size and 4 one bool.
        unsafe {
            ok(ghostty_mouse_encoder_set(
                self.encoder,
                3,
                ptr::from_ref(&size).cast(),
            ));
            ok(ghostty_mouse_encoder_set(
                self.encoder,
                4,
                ptr::from_ref(&options.any_button_pressed).cast(),
            ));
        }
    }

    /// Take the mode and format from a terminal, as an embedder does, and the rest from `options`.
    pub(crate) fn set_from_terminal(&mut self, terminal: Handle, options: &mouse_encode::Options) {
        self.set_view(options);
        // SAFETY: both handles are live.
        ok(unsafe { ghostty_mouse_encoder_set_from_terminal(self.encoder, terminal) });
    }

    /// Encode one event.
    pub fn encode(&mut self, event: &mouse_encode::Event) -> Vec<u8> {
        let handle = self.event;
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
                self.encoder,
                handle,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            ));
        }
        out[..written].to_vec()
    }
}

/// Encode a paste.
pub fn encode_paste(text: &[u8], bracketed: bool) -> Vec<u8> {
    let mut input = text.to_vec();
    // Pasting only replaces bytes, and a bracketed paste adds two six-byte sequences.
    let mut out = vec![0; text.len() + 16];
    let mut written = 0;
    // SAFETY: the reference may change `input`, and both buffers are as long as stated.
    ok(unsafe {
        ghostty_paste_encode(
            input.as_mut_ptr(),
            input.len(),
            bracketed,
            out.as_mut_ptr(),
            out.len(),
            &mut written,
        )
    });
    out.truncate(written);
    out
}

/// Whether a paste needs no confirmation.
pub fn paste_is_safe(text: &[u8]) -> bool {
    // SAFETY: the pointer and length describe `text`.
    unsafe { ghostty_paste_is_safe(text.as_ptr(), text.len()) }
}
