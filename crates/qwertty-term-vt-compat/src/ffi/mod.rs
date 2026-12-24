//! The C library's interface, implemented in Rust on `qwertty-term-vt`.
//!
//! `types.rs` and `layouts.rs` are libghostty-rs's generated bindings without the `extern "C"`
//! blocks. The other modules define those functions. They keep the C calling convention, layouts
//! and return codes, so the safe modules above them run unchanged, but they export no symbols: a
//! program can link this crate and the real library together.
#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    missing_docs,
    missing_debug_implementations,
    missing_copy_implementations,
    clippy::all,
    clippy::allow_attributes_without_reason,
    clippy::pedantic,
    rustdoc::all,
    reason = "names and shapes are fixed by the C library"
)]

mod basic;
mod clipboard;
mod effects;
#[cfg(feature = "extra")]
pub(crate) mod extra;
mod formatter;
mod gesture;
mod grid;
mod input;
mod kitty;
mod layouts;
mod missing;
mod parsers;
mod render;
mod search;
mod selection;
mod signatures;
mod snapshot;
mod support;
mod sys;
mod terminal;
mod types;

pub use basic::*;
pub use clipboard::*;
pub use formatter::*;
pub use gesture::*;
pub use grid::*;
pub use input::*;
pub use kitty::*;
pub use missing::*;
pub use parsers::*;
pub use render::*;
pub use search::*;
pub use selection::*;
pub use snapshot::*;
pub use sys::*;
pub use terminal::*;
pub use types::*;

#[doc(inline)]
pub use crate::sized;

use core::ops::Deref;
/// Initialize a "sized" FFI object.
#[macro_export]
macro_rules! sized {
    ($ty:ty) => {{
        // SAFETY: An all-zero bit pattern is explicitly guaranteed
        // to always be safe in libghostty's sized structs.
        let mut t = unsafe { ::core::mem::zeroed::<$ty>() };
        t.size = ::core::mem::size_of::<$ty>();
        t
    }};
}

impl<S> From<S> for String
where
    S: Deref<Target = [u8]>,
{
    fn from(value: S) -> Self {
        Self {
            ptr: value.as_ptr(),
            len: value.len(),
        }
    }
}

impl String {
    /// Borrow the string as raw bytes. A null pointer is treated as an empty
    /// string; the C API does not promise a non-null pointer for zero-length
    /// strings, and `slice::from_raw_parts` requires one even at length zero.
    ///
    /// # Safety
    ///
    /// The caller must uphold that the associated lifetime is valid
    /// with the given context behind the FFI string.
    pub unsafe fn to_bytes<'a>(self) -> &'a [u8] {
        if self.ptr.is_null() {
            return &[];
        }
        // SAFETY: To be upheld by caller
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// # Safety
    ///
    /// The caller must uphold that the associated lifetime is valid
    /// with the given context behind the FFI string, and that it contains
    /// valid UTF-8 data.
    pub unsafe fn to_str<'a>(self) -> &'a str {
        // SAFETY: To be upheld by caller
        unsafe { core::str::from_utf8_unchecked(self.to_bytes()) }
    }
}
