//! Snapshot decoders and terminals that are freed in either order, and calls from callbacks.
//!
//! The safe API frees them in the right order. The functions under it cannot rely on that.
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "every handle is used only while the test holds it"
)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use qwertty_term_vt_compat::ffi::*;

fn terminal() -> Terminal {
    let mut terminal = null_mut();
    let result = unsafe { ghostty_terminal_new(null(), &mut terminal, 20, 3) };
    assert_eq!(result, Result::SUCCESS);
    terminal
}

fn write(terminal: Terminal, bytes: &[u8]) {
    unsafe { ghostty_terminal_vt_write(terminal, bytes.as_ptr(), bytes.len()) };
}

/// A snapshot with enough history for several calls to `next`.
fn snapshot() -> Vec<u8> {
    let terminal = terminal();
    for row in 0..4000 {
        write(terminal, format!("row {row}\r\n").as_bytes());
    }
    snapshot_of(terminal)
}

/// Save a terminal and free it.
fn snapshot_of(terminal: Terminal) -> Vec<u8> {
    let (mut ptr, mut len) = (null_mut(), 0);
    unsafe {
        let result = ghostty_snapshot_encode_alloc(terminal, null(), &mut ptr, &mut len);
        assert_eq!(result, Result::SUCCESS);
        let bytes = core::slice::from_raw_parts(ptr, len).to_vec();
        ghostty_free(null(), ptr, len);
        ghostty_terminal_free(terminal);
        bytes
    }
}

fn ready(bytes: &[u8]) -> (SnapshotDecoder, Terminal) {
    let (mut decoder, mut terminal) = (null_mut(), null_mut());
    unsafe {
        let result =
            ghostty_snapshot_decoder_new_buf(null(), &mut decoder, bytes.as_ptr(), bytes.len());
        assert_eq!(result, Result::SUCCESS);
        let result = ghostty_snapshot_decoder_ready(decoder, &mut terminal);
        assert_eq!(result, Result::SUCCESS);
        assert_eq!(ghostty_snapshot_decoder_next(decoder), Result::SUCCESS);
    }
    (decoder, terminal)
}

#[test]
fn a_decoder_outlives_its_terminal() {
    let bytes = snapshot();
    let (decoder, terminal) = ready(&bytes);
    unsafe {
        ghostty_terminal_free(terminal);
        assert_eq!(
            ghostty_snapshot_decoder_next(decoder),
            Result::INVALID_VALUE
        );
        ghostty_snapshot_decoder_free(decoder);
    }
}

#[test]
fn a_terminal_outlives_its_decoder() {
    let bytes = snapshot();
    let (decoder, terminal) = ready(&bytes);
    unsafe { ghostty_snapshot_decoder_free(decoder) };
    write(terminal, b"still here");
    unsafe { ghostty_terminal_free(terminal) };
}

unsafe extern "C" fn on_bell(terminal: Terminal, userdata: *mut c_void) {
    unsafe {
        let mut len = 0;
        let mut max = 0usize;
        let limit = 10usize;
        *userdata.cast() = [
            ghostty_snapshot_encode_buf(terminal, null_mut(), 0, &mut len),
            ghostty_terminal_continuation_buf(terminal, null_mut(), 0, &mut len),
            ghostty_terminal_get(
                terminal,
                TerminalData::CONTINUATION_MAX_BYTES,
                (&raw mut max).cast(),
            ),
            ghostty_terminal_set(
                terminal,
                TerminalOption::CONTINUATION_MAX_BYTES,
                (&raw const limit).cast(),
            ),
        ];
    }
}

#[test]
fn a_callback_cannot_reach_the_parser() {
    let terminal = terminal();
    let mut results = [Result::SUCCESS; 4];
    unsafe {
        ghostty_terminal_set(
            terminal,
            TerminalOption::USERDATA,
            (&raw mut results).cast(),
        );
        ghostty_terminal_set(terminal, TerminalOption::BELL, on_bell as *const c_void);
        write(terminal, b"\x07");
        ghostty_terminal_free(terminal);
    }
    assert_eq!(results, [Result::INVALID_VALUE; 4]);
}

/// A caller can tell a snapshot that is too large from a damaged one.
#[test]
fn an_oversized_snapshot_is_not_reported_as_damaged() {
    let ready = |bytes: &[u8]| {
        let (mut decoder, mut terminal) = (null_mut(), null_mut());
        unsafe {
            let result =
                ghostty_snapshot_decoder_new_buf(null(), &mut decoder, bytes.as_ptr(), bytes.len());
            assert_eq!(result, Result::SUCCESS);
            let result = ghostty_snapshot_decoder_ready(decoder, &mut terminal);
            ghostty_snapshot_decoder_free(decoder);
            assert!(terminal.is_null());
            result
        }
    };
    // One column more than fits.
    let bytes = snapshot_of(unsafe {
        let mut terminal = null_mut();
        let result = ghostty_terminal_new(null(), &mut terminal, 16 * 1024 + 1, 1024);
        assert_eq!(result, Result::SUCCESS);
        terminal
    });
    assert_eq!(ready(&bytes), Result::LIMIT_EXCEEDED);

    let mut bytes = snapshot();
    assert_eq!(ready(&bytes[..40]), Result::INVALID_VALUE);
    // A damaged length: the first record's, after the magic, the version and the record's type.
    bytes[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(ready(&bytes), Result::INVALID_VALUE);
}
