//! Process-wide hooks: PNG decoding, logging and random bytes.
//!
//! Ports `src/terminal/c/sys.zig` at `vt-1.1.0`.

use super::*;
use core::ffi::c_void;
use std::io::Write as _;
use std::sync::{PoisonError, RwLock};

#[derive(Clone, Copy)]
pub(super) struct Hooks {
    pub(super) userdata: *mut c_void,
    pub(super) decode_png: SysDecodePngFn,
    pub(super) log: SysLogFn,
    pub(super) random_secure: SysRandomSecureFn,
}

// SAFETY: The hooks are shared by the whole process, and the caller must make the userdata usable
// from every thread that calls the library, as with the C library.
unsafe impl Send for Hooks {}
// SAFETY: As above.
unsafe impl Sync for Hooks {}

static HOOKS: RwLock<Hooks> = RwLock::new(Hooks {
    userdata: core::ptr::null_mut(),
    decode_png: None,
    log: None,
    random_secure: None,
});

#[expect(
    dead_code,
    reason = "the engine takes its image decoder and random source from the caller next"
)]
pub(super) fn hooks() -> Hooks {
    *HOOKS.read().unwrap_or_else(PoisonError::into_inner)
}

pub unsafe extern "C" fn ghostty_sys_set(
    option: SysOption::Type,
    value: *const c_void,
) -> Result::Type {
    let mut hooks = HOOKS.write().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Each option documents the function type its value has, and an `Option` of a function
    // pointer has the same representation as a nullable pointer.
    unsafe {
        match option {
            SysOption::INVALID => return Result::INVALID_VALUE,
            SysOption::USERDATA => hooks.userdata = value.cast_mut(),
            SysOption::DECODE_PNG => hooks.decode_png = core::mem::transmute(value),
            SysOption::LOG => hooks.log = core::mem::transmute(value),
            SysOption::RANDOM_SECURE => hooks.random_secure = core::mem::transmute(value),
            _ => return Result::UNSUPPORTED,
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_sys_log_stderr(
    _userdata: *mut c_void,
    level: SysLogLevel::Type,
    scope: *const u8,
    scope_len: usize,
    message: *const u8,
    message_len: usize,
) {
    let bytes = |ptr, len| {
        std::string::String::from_utf8_lossy(
            // SAFETY: The caller passes pointers that are valid for their lengths.
            unsafe { String { ptr, len }.to_bytes() },
        )
    };
    let level = match level {
        SysLogLevel::ERROR => "error",
        SysLogLevel::WARNING => "warning",
        SysLogLevel::INFO => "info",
        _ => "debug",
    };
    let message = bytes(message, message_len);
    let scope = bytes(scope, scope_len);
    let line = if scope.is_empty() {
        format!("[{level}]: {message}\n")
    } else {
        format!("[{level}]({scope}): {message}\n")
    };
    // Logging must not fail the caller, so a closed stderr is ignored.
    let _ = std::io::stderr().write_all(line.as_bytes());
}
