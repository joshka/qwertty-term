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
}
