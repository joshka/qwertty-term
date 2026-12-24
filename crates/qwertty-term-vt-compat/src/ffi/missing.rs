//! Functions that are not implemented yet. Each reports failure and does nothing.
//!
//! Move a function out of here when it gets a real implementation.

use super::*;

/// What a missing function returns.
trait Missing {
    fn missing() -> Self;
}

macro_rules! missing {
    ($($name:ident($($param:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(#[allow(unused_variables, reason = "not implemented yet")]
        pub unsafe extern "C" fn $name($($param: $ty),*) $(-> $ret)? {
            Missing::missing()
        })*
    };
}

impl Missing for () {
    fn missing() -> Self {}
}
impl Missing for bool {
    fn missing() -> Self {
        false
    }
}
impl Missing for Result::Type {
    fn missing() -> Self {
        Result::UNSUPPORTED
    }
}
impl Missing for usize {
    fn missing() -> Self {
        0
    }
}
impl Missing for u8 {
    fn missing() -> Self {
        0
    }
}
impl Missing for u16 {
    fn missing() -> Self {
        0
    }
}
impl Missing for u32 {
    fn missing() -> Self {
        0
    }
}
impl Missing for f64 {
    fn missing() -> Self {
        0.0
    }
}
macro_rules! missing_default {
    ($($ty:ty),*) => {
        $(impl Missing for $ty {
            fn missing() -> Self {
                Self::default()
            }
        })*
    };
}
missing_default!(MousePosition, String, KeyEventWin32);
impl<T> Missing for *const T {
    fn missing() -> Self {
        core::ptr::null()
    }
}
impl<T> Missing for *mut T {
    fn missing() -> Self {
        core::ptr::null_mut()
    }
}

#[rustfmt::skip]
missing! {
    ghostty_type_json() -> *const ::core::ffi::c_char;
    ghostty_terminal_continuation_write(terminal: Terminal, writer: Writer) -> Result::Type;
    ghostty_terminal_continuation_buf(terminal: Terminal, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_terminal_continuation_alloc(terminal: Terminal, allocator: *const Allocator, out_ptr: *mut *mut u8, out_len: *mut usize) -> Result::Type;
    ghostty_terminal_compression_activity(terminal: Terminal, out_activity: *mut u64) -> Result::Type;
    ghostty_terminal_compress(terminal: Terminal, mode: TerminalCompressionMode::Type, out_result: *mut TerminalCompressionResult::Type) -> Result::Type;
    ghostty_terminal_paste(terminal: Terminal, paste: *const Paste, out_pasted: *mut bool) -> Result::Type;
    ghostty_search_new(allocator: *const Allocator, out_search: *mut Search, terminal: Terminal) -> Result::Type;
    ghostty_search_free(search: Search);
    ghostty_search_tick(search: Search, out_status: *mut SearchStatus::Type) -> Result::Type;
    ghostty_search_feed(search: Search) -> Result::Type;
    ghostty_search_run(search: Search) -> Result::Type;
    ghostty_search_select_next(search: Search) -> Result::Type;
    ghostty_search_select_prev(search: Search) -> Result::Type;
    ghostty_search_set(search: Search, option: SearchOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_search_get(search: Search, data: SearchData::Type, value: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_search_get_multi(search: Search, count: usize, keys: *const SearchData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_snapshot_encode(terminal: Terminal, writer: Writer) -> Result::Type;
    ghostty_snapshot_encode_buf(terminal: Terminal, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_snapshot_encode_alloc(terminal: Terminal, allocator: *const Allocator, out_ptr: *mut *mut u8, out_len: *mut usize) -> Result::Type;
    ghostty_snapshot_decoder_new(allocator: *const Allocator, decoder: *mut SnapshotDecoder, reader: Reader) -> Result::Type;
    ghostty_snapshot_decoder_new_buf(allocator: *const Allocator, decoder: *mut SnapshotDecoder, ptr: *const u8, len: usize) -> Result::Type;
    ghostty_snapshot_decoder_free(decoder: SnapshotDecoder);
    ghostty_snapshot_decoder_set(decoder: SnapshotDecoder, option: SnapshotDecoderOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_snapshot_decoder_ready(decoder: SnapshotDecoder, terminal: *mut Terminal) -> Result::Type;
    ghostty_snapshot_decoder_next(decoder: SnapshotDecoder) -> Result::Type;
    ghostty_snapshot_decoder_decode(decoder: SnapshotDecoder, terminal: *mut Terminal) -> Result::Type;
    ghostty_snapshot_decoder_get(decoder: SnapshotDecoder, data: SnapshotDecoderData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_snapshot_decoder_get_multi(decoder: SnapshotDecoder, count: usize, keys: *const SnapshotDecoderData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
}
