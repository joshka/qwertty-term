//! Process-wide hooks: PNG decoding, logging and random bytes.
//!
//! Ports `src/terminal/c/sys.zig` at `vt-1.1.0`.

use super::*;
use core::ffi::c_void;
use qwertty_term_vt::kitty::image::{DecodedPng, Error as ImageError, PngDecoder};
use qwertty_term_vt::log::{Level, Log, LogSink};
use qwertty_term_vt::random::{self, EntropyUnavailable};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, PoisonError, RwLock};

#[derive(Clone, Copy)]
struct Hooks {
    userdata: *mut c_void,
    decode_png: SysDecodePngFn,
    log: SysLogFn,
    random_secure: SysRandomSecureFn,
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

/// Whether `HOOKS.decode_png` is set. Every write asks, and small writes notice the cost of a lock.
static DECODES_PNG: AtomicBool = AtomicBool::new(false);

fn hooks() -> Hooks {
    *HOOKS.read().unwrap_or_else(PoisonError::into_inner)
}

/// The engine's decoder for the installed hook, if there is one.
pub(super) fn png_decoder() -> Option<PngDecoder> {
    DECODES_PNG
        .load(Ordering::Acquire)
        .then_some(decode_png as PngDecoder)
}

/// The log of every terminal, which sends messages to the installed hook. Some messages are sent
/// once in the life of the process, as by the C library.
pub(super) fn log() -> &'static Log {
    static LOG: LazyLock<Log> = LazyLock::new(|| Log::new(Hook));
    &LOG
}

struct Hook;

impl LogSink for Hook {
    fn enabled(&self) -> bool {
        hooks().log.is_some()
    }

    fn log(&self, level: Level, scope: &str, message: &[u8]) {
        let hooks = hooks();
        let Some(log) = hooks.log else { return };
        let level = match level {
            Level::Error => SysLogLevel::ERROR,
            Level::Warning => SysLogLevel::WARNING,
            _ => SysLogLevel::INFO,
        };
        // SAFETY: The hook takes these types, and the strings are valid for the call.
        unsafe {
            log(
                hooks.userdata,
                level,
                scope.as_ptr(),
                scope.len(),
                message.as_ptr(),
                message.len(),
            );
        }
    }
}

/// Get random bytes from the installed hook.
fn random_secure(buf: &mut [u8]) -> core::result::Result<(), EntropyUnavailable> {
    let hooks = hooks();
    let fill = hooks.random_secure.ok_or(EntropyUnavailable)?;
    // SAFETY: The hook takes these types and fills in the buffer.
    let ok = unsafe { fill(hooks.userdata, buf.as_mut_ptr(), buf.len()) };
    ok.then_some(()).ok_or(EntropyUnavailable)
}

/// Decode a PNG with the installed hook.
fn decode_png(data: &[u8]) -> core::result::Result<DecodedPng, ImageError> {
    let hooks = hooks();
    let decode = hooks.decode_png.ok_or(ImageError::InvalidData)?;
    let mut image = SysImage {
        width: 0,
        height: 0,
        data: core::ptr::null_mut(),
        data_len: 0,
    };
    // SAFETY: The hook takes these types, and fills in a buffer made with the allocator it is
    // given. The buffer is copied and then freed with that allocator.
    unsafe {
        let ok = decode(
            hooks.userdata,
            &GLOBAL.0,
            data.as_ptr(),
            data.len(),
            &mut image,
        );
        if !ok || image.data.is_null() {
            return Err(ImageError::InvalidData);
        }
        let pixels = core::slice::from_raw_parts(image.data, image.data_len).to_vec();
        ghostty_free(&GLOBAL.0, image.data, image.data_len);
        Ok(DecodedPng {
            width: image.width,
            height: image.height,
            data: pixels,
        })
    }
}

struct Global(Allocator);

// SAFETY: The allocator has no state, and its table is constant.
unsafe impl Sync for Global {}

/// Rust's allocator behind the C interface, for hooks that must be given one.
static GLOBAL: Global = Global(Allocator {
    ctx: core::ptr::null_mut(),
    vtable: &AllocatorVtable {
        alloc: Some(global_alloc),
        resize: Some(global_resize),
        remap: Some(global_remap),
        free: Some(global_free),
        reserved: [core::ptr::null_mut(); 4],
    },
});

fn layout(len: usize, alignment: u8) -> Option<std::alloc::Layout> {
    let align = 1usize.checked_shl(alignment.into())?;
    std::alloc::Layout::from_size_align(len, align).ok()
}

unsafe extern "C" fn global_alloc(
    _ctx: *mut c_void,
    len: usize,
    alignment: u8,
    _ret_addr: usize,
) -> *mut c_void {
    match layout(len, alignment) {
        // SAFETY: The layout is not zero-sized.
        Some(layout) if len > 0 => unsafe { std::alloc::alloc(layout).cast() },
        _ => core::ptr::null_mut(),
    }
}

/// Resizing in place is optional, and Rust's allocator cannot do it.
unsafe extern "C" fn global_resize(
    _ctx: *mut c_void,
    _memory: *mut c_void,
    _memory_len: usize,
    _alignment: u8,
    _new_len: usize,
    _ret_addr: usize,
) -> bool {
    false
}

/// A null result asks the caller to allocate and copy.
unsafe extern "C" fn global_remap(
    _ctx: *mut c_void,
    _memory: *mut c_void,
    _memory_len: usize,
    _alignment: u8,
    _new_len: usize,
    _ret_addr: usize,
) -> *mut c_void {
    core::ptr::null_mut()
}

unsafe extern "C" fn global_free(
    _ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment: u8,
    _ret_addr: usize,
) {
    if let Some(layout) = layout(memory_len, alignment)
        && !memory.is_null()
        && memory_len > 0
    {
        // SAFETY: The memory came from `global_alloc` with this length and alignment.
        unsafe { std::alloc::dealloc(memory.cast(), layout) };
    }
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
            SysOption::DECODE_PNG => {
                hooks.decode_png = core::mem::transmute(value);
                DECODES_PNG.store(hooks.decode_png.is_some(), Ordering::Release);
            }
            SysOption::LOG => hooks.log = core::mem::transmute(value),
            SysOption::RANDOM_SECURE => {
                hooks.random_secure = core::mem::transmute(value);
                random::set_random_source(hooks.random_secure.map(|_| random_secure as _));
            }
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
