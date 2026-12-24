//! Helpers shared by the C function implementations.

use super::*;
use core::ffi::c_void;

/// Write `value` to an untyped out-pointer.
///
/// # Safety
///
/// `out` must be null or valid for writing a `T`.
pub(super) unsafe fn put<T>(out: *mut c_void, value: T) -> Result::Type {
    if out.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { out.cast::<T>().write(value) };
    Result::SUCCESS
}

/// Borrow a C pointer and length. A null pointer is `None`, even at length zero.
///
/// # Safety
///
/// `ptr` must be null or valid for `len` elements for the lifetime `'a`.
pub(super) unsafe fn slice<'a, T>(ptr: *const T, len: usize) -> Option<&'a [T]> {
    // SAFETY: Checked for null here; upheld by the caller.
    (!ptr.is_null()).then(|| unsafe { core::slice::from_raw_parts(ptr, len) })
}

/// Copy `data` into the caller's buffer and report its length.
///
/// When it doesn't fit, this reports the length needed and returns `OUT_OF_SPACE`.
///
/// # Safety
///
/// `buf` must be null or valid for writing `cap` elements, and `out_written` null or writable.
pub(super) unsafe fn fill<T: Copy>(
    data: &[T],
    buf: *mut T,
    cap: usize,
    out_written: *mut usize,
) -> Result::Type {
    if out_written.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { out_written.write(data.len()) };
    if data.is_empty() {
        return Result::SUCCESS;
    }
    if buf.is_null() || cap < data.len() {
        return Result::OUT_OF_SPACE;
    }
    // SAFETY: The buffer is non-null and at least as long as `data`.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
    Result::SUCCESS
}

/// Run a getter over parallel arrays of keys and out-pointers.
///
/// Stops at the first failure and reports its index, or `count` when all succeed.
///
/// # Safety
///
/// `keys` and `values` must be null or valid for `count` elements.
pub(super) unsafe fn get_multi<K: Copy>(
    count: usize,
    keys: *const K,
    values: *mut *mut c_void,
    out_written: *mut usize,
    mut get: impl FnMut(K, *mut c_void) -> Result::Type,
) -> Result::Type {
    if keys.is_null() || values.is_null() {
        return Result::INVALID_VALUE;
    }
    let mut result = Result::SUCCESS;
    let mut done = 0;
    while done < count {
        // SAFETY: `done` is below `count`; upheld by the caller.
        result = unsafe { get(*keys.add(done), *values.add(done)) };
        if result != Result::SUCCESS {
            break;
        }
        done += 1;
    }
    if !out_written.is_null() {
        // SAFETY: Checked for null here; upheld by the caller.
        unsafe { out_written.write(done) };
    }
    result
}

/// Whether a caller's sized struct has every field this library knows.
///
/// The C library also accepts smaller structs from callers built against older headers. Callers
/// here are compiled with this crate, so only a zeroed or corrupt size can be smaller.
pub(super) fn sized_ok<T>(size: usize) -> bool {
    size >= size_of::<T>()
}

impl From<qwertty_term_vt::color::Rgb> for ColorRgb {
    fn from(c: qwertty_term_vt::color::Rgb) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

impl From<ColorRgb> for qwertty_term_vt::color::Rgb {
    fn from(c: ColorRgb) -> Self {
        Self::new(c.r, c.g, c.b)
    }
}

/// Convert an engine palette to the C layout.
pub(super) fn palette_c(p: &qwertty_term_vt::color::Palette) -> [ColorRgb; 256] {
    p.map(Into::into)
}

/// Hand `value` to the caller as an opaque handle.
///
/// The value always lives on the global heap. A custom allocator passed to a constructor is
/// honored only for buffers the caller frees with it, because the engine has no allocator
/// parameter.
///
/// # Safety
///
/// `out` must be null or writable, and `H` the opaque type that stands for `T`.
pub(super) unsafe fn new_handle<T, H>(out: *mut *mut H, value: T) -> Result::Type {
    if out.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { out.write(Box::into_raw(Box::new(value)).cast()) };
    Result::SUCCESS
}

/// Free a handle made by [`new_handle`]. Null is ignored.
///
/// # Safety
///
/// `handle` must be null or come from `new_handle::<T, H>` and not have been freed.
pub(super) unsafe fn free_handle<T, H>(handle: *mut H) {
    if !handle.is_null() {
        // SAFETY: Upheld by the caller.
        drop(unsafe { Box::from_raw(handle.cast::<T>()) });
    }
}

/// Read an optional setting. A null pointer means "use the default".
///
/// # Safety
///
/// `value` must be null or point to a `T`.
pub(super) unsafe fn setting<T: Copy>(value: *const c_void) -> Option<T> {
    // SAFETY: Upheld by the caller.
    unsafe { value.cast::<T>().as_ref().copied() }
}

/// Hand `data` to the caller in a buffer from their allocator. Empty data is a null buffer.
///
/// # Safety
///
/// `allocator` must be null or valid, and the out-pointers null or writable.
pub(super) unsafe fn fill_alloc(
    data: &[u8],
    allocator: *const Allocator,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> Result::Type {
    if out_ptr.is_null() || out_len.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Checked for null above. The buffer is as long as `data`. The rest is upheld by the
    // caller.
    unsafe {
        let buf = ghostty_alloc(allocator, data.len());
        if buf.is_null() && !data.is_empty() {
            return Result::OUT_OF_MEMORY;
        }
        if !buf.is_null() {
            core::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
        }
        out_ptr.write(buf);
        out_len.write(data.len());
    }
    Result::SUCCESS
}

/// Pass `data` to the caller's writer in pieces of at most 4 KiB, as the C library does.
///
/// # Safety
///
/// `writer` must hold a valid callback, or none.
pub(super) unsafe fn write_all(data: &[u8], writer: Writer) -> Result::Type {
    let Some(write) = writer.write else {
        return Result::INVALID_VALUE;
    };
    for chunk in data.chunks(4096) {
        // SAFETY: Upheld by the caller.
        if !unsafe { write(writer.userdata, chunk.as_ptr(), chunk.len()) } {
            return Result::IO_ERROR;
        }
    }
    Result::SUCCESS
}
