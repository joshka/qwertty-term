//! Hand-written FFI declarations for the subset of the libghostty-vt C API
//! used by the differential harness.
//!
//! Source of truth: `include/ghostty/vt/{terminal,formatter,types}.h` in the
//! ghostty checkout (tag `vt-1.1.0`). Struct layouts
//! below must match the C definitions exactly; all enums are C `int` on the Zig side.
//!
//! See `docs/analysis/libghostty-vt-c-api.md` for API semantics, ownership
//! rules, and gotchas.

#![allow(dead_code)]

use std::ffi::{c_int, c_void};

/// `GhosttyResult` (types.h). Note: `zig-out/include/ghostty/vt/result.h` is
/// a stale artifact from an older build; `types.h` is authoritative.
pub const GHOSTTY_SUCCESS: c_int = 0;
pub const GHOSTTY_OUT_OF_MEMORY: c_int = -1;
pub const GHOSTTY_INVALID_VALUE: c_int = -2;
pub const GHOSTTY_OUT_OF_SPACE: c_int = -3;
pub const GHOSTTY_NO_VALUE: c_int = -4;

/// `GhosttyTerminalData` (terminal.h) — keys for `ghostty_terminal_get`.
pub const GHOSTTY_TERMINAL_DATA_COLS: c_int = 1;
pub const GHOSTTY_TERMINAL_DATA_ROWS: c_int = 2;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_X: c_int = 3;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_Y: c_int = 4;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_PENDING_WRAP: c_int = 5;
pub const GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN: c_int = 6;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE: c_int = 7;
pub const GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING: c_int = 11;
pub const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: c_int = 15;

/// `GhosttyTerminalScreen` (terminal.h) — value of `ACTIVE_SCREEN`.
pub const GHOSTTY_TERMINAL_SCREEN_ALTERNATE: c_int = 1;

/// `GhosttyFormatterFormat` (types.h).
pub const GHOSTTY_FORMATTER_FORMAT_PLAIN: c_int = 0;
pub const GHOSTTY_FORMATTER_FORMAT_VT: c_int = 1;
pub const GHOSTTY_FORMATTER_FORMAT_HTML: c_int = 2;

/// `GhosttyTerminalOption` (terminal.h) — keys for `ghostty_terminal_set`.
pub const GHOSTTY_TERMINAL_OPT_USERDATA: c_int = 1;
/// Callback invoked when the terminal needs to write reply bytes back to the
/// pty (DECRQM/DSR/DA/kitty-keyboard-query/etc.). Round-2 addition: wires up
/// the reply channel the harness previously left unregistered.
pub const GHOSTTY_TERMINAL_OPT_WRITE_PTY: c_int = 2;
/// Scrollback byte budget (`size_t *`).
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES: c_int = 28;

/// `GhosttyFormatterOption` (formatter.h) — keys for `ghostty_formatter_set`.
pub const GHOSTTY_FORMATTER_OPT_EMIT: c_int = 1;
pub const GHOSTTY_FORMATTER_OPT_TRIM: c_int = 3;
/// Bit flags for the terminal state emitted besides the grid (`uint32_t *`). Defaults to all.
pub const GHOSTTY_FORMATTER_OPT_EXTRAS: c_int = 5;

/// Opaque `struct GhosttyTerminalImpl` behind `GhosttyTerminal`.
#[repr(C)]
pub struct GhosttyTerminalImpl {
    _opaque: [u8; 0],
}
/// `GhosttyTerminal` — opaque terminal handle.
pub type GhosttyTerminal = *mut GhosttyTerminalImpl;

/// Opaque `struct GhosttyFormatterImpl` behind `GhosttyFormatter`.
#[repr(C)]
pub struct GhosttyFormatterImpl {
    _opaque: [u8; 0],
}
/// `GhosttyFormatter` — opaque formatter handle.
pub type GhosttyFormatter = *mut GhosttyFormatterImpl;

/// `GhosttyAllocator` (allocator.h). We only ever pass NULL (default
/// allocator), so the struct body is left opaque.
#[repr(C)]
pub struct GhosttyAllocator {
    _opaque: [u8; 0],
}

/// `GhosttyTerminalWritePtyFn` (terminal.h). Called synchronously during
/// `ghostty_terminal_vt_write` whenever the reference engine produces reply
/// bytes (DECRQM `$y`, DSR/CPR, kitty-keyboard query, DECRQSS, etc.). `data`
/// is only valid for the duration of the call.
pub type GhosttyTerminalWritePtyFn = unsafe extern "C" fn(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
);

unsafe extern "C" {
    /// Create a terminal. `allocator` may be NULL for the default allocator.
    pub fn ghostty_terminal_new(
        allocator: *const GhosttyAllocator,
        terminal: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> c_int;

    /// Free a terminal. NULL is a no-op.
    pub fn ghostty_terminal_free(terminal: GhosttyTerminal);

    /// Set an option on the terminal (callbacks + userdata). `value` is
    /// passed directly for pointer-typed options (callbacks, userdata);
    /// NULL clears the option to its default.
    pub fn ghostty_terminal_set(
        terminal: GhosttyTerminal,
        option: c_int,
        value: *const c_void,
    ) -> c_int;

    /// Feed raw VT bytes. Never fails; malformed input is logged internally.
    pub fn ghostty_terminal_vt_write(terminal: GhosttyTerminal, data: *const u8, len: usize);

    /// Resize the grid (primary screen reflows).
    pub fn ghostty_terminal_resize(
        terminal: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> c_int;

    /// Read typed data; `out` must point at the type documented for `data`.
    pub fn ghostty_terminal_get(terminal: GhosttyTerminal, data: c_int, out: *mut c_void) -> c_int;

    /// Create a formatter over the terminal's active screen. The terminal
    /// must outlive the formatter.
    pub fn ghostty_formatter_terminal_new(
        allocator: *const GhosttyAllocator,
        formatter: *mut GhosttyFormatter,
        terminal: GhosttyTerminal,
    ) -> c_int;

    /// Set a formatter option; `value` points at the type documented for it.
    pub fn ghostty_formatter_set(
        formatter: GhosttyFormatter,
        option: c_int,
        value: *const c_void,
    ) -> c_int;

    /// Format current terminal state into `buf`. With `buf == NULL`, returns
    /// `GHOSTTY_OUT_OF_SPACE` and writes the required size to `out_written`.
    pub fn ghostty_formatter_format_buf(
        formatter: GhosttyFormatter,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> c_int;

    /// Free a formatter. NULL is a no-op.
    pub fn ghostty_formatter_free(formatter: GhosttyFormatter);
}
