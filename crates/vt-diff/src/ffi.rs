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
pub const GHOSTTY_IO_ERROR: c_int = -5;
pub const GHOSTTY_REJECTED: c_int = -7;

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
/// More callbacks, each called with the terminal and the user data.
pub const GHOSTTY_TERMINAL_OPT_BELL: c_int = 3;
pub const GHOSTTY_TERMINAL_OPT_TITLE_CHANGED: c_int = 6;
pub const GHOSTTY_TERMINAL_OPT_PWD_CHANGED: c_int = 26;
pub const GHOSTTY_TERMINAL_OPT_RENDER_HOLD: c_int = 42;
pub const GHOSTTY_TERMINAL_OPT_RESET: c_int = 44;
/// Scrollback byte budget (`size_t *`).
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES: c_int = 28;

/// Longest unfinished escape sequence to keep, so that a snapshot can be taken inside one.
pub const GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES: c_int = 32;
/// Whether CSI 21 t may report the title (`bool *`). Off by default.
pub const GHOSTTY_SNAPSHOT_DECODER_OPT_MAX_CONTINUATION_BYTES: c_int = 1;
pub const GHOSTTY_SNAPSHOT_DECODER_OPT_RETAIN_CONTINUATION: c_int = 2;
pub const GHOSTTY_SNAPSHOT_DECODER_OPT_COMPRESS_HISTORY: c_int = 3;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_SCREEN: c_int = 5;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_ROWS: c_int = 6;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_REMAINING: c_int = 7;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_KIND: c_int = 11;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_ID: c_int = 12;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_FRAME: c_int = 13;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_BYTES: c_int = 14;
pub const GHOSTTY_TERMINAL_OPT_TITLE_REPORT: c_int = 33;

/// More `GhosttyTerminalData` keys.
pub const GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS: c_int = 8;
pub const GHOSTTY_TERMINAL_DATA_SCROLLBAR: c_int = 9;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_SGR_STYLE: c_int = 10;
pub const GHOSTTY_TERMINAL_DATA_TITLE: c_int = 12;
pub const GHOSTTY_TERMINAL_DATA_PWD: c_int = 13;
pub const GHOSTTY_TERMINAL_DATA_TOTAL_ROWS: c_int = 14;
pub const GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND: c_int = 18;
pub const GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND: c_int = 19;
pub const GHOSTTY_TERMINAL_DATA_COLOR_CURSOR: c_int = 20;
pub const GHOSTTY_TERMINAL_DATA_COLOR_PALETTE: c_int = 21;
pub const GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS: c_int = 30;
pub const GHOSTTY_TERMINAL_DATA_MODE: c_int = 37;
pub const GHOSTTY_TERMINAL_DATA_MOUSE_SHAPE: c_int = 41;

/// `GhosttyPointTag` (point.h): the whole screen including scrollback.
pub const GHOSTTY_POINT_TAG_SCREEN: c_int = 2;

/// `GhosttyCellData` (screen.h) keys for `ghostty_cell_get`.
pub const GHOSTTY_CELL_DATA_CODEPOINT: c_int = 1;
pub const GHOSTTY_CELL_DATA_CONTENT_TAG: c_int = 2;
pub const GHOSTTY_CELL_DATA_WIDE: c_int = 3;
pub const GHOSTTY_CELL_DATA_HAS_HYPERLINK: c_int = 7;
pub const GHOSTTY_CELL_DATA_PROTECTED: c_int = 8;
pub const GHOSTTY_CELL_DATA_SEMANTIC_CONTENT: c_int = 9;
pub const GHOSTTY_CELL_DATA_COLOR_PALETTE: c_int = 10;
pub const GHOSTTY_CELL_DATA_COLOR_RGB: c_int = 11;

/// `GhosttyRowData` (screen.h) keys for `ghostty_row_get`.
pub const GHOSTTY_ROW_DATA_WRAP: c_int = 1;
pub const GHOSTTY_ROW_DATA_WRAP_CONTINUATION: c_int = 2;
pub const GHOSTTY_ROW_DATA_SEMANTIC_PROMPT: c_int = 6;
pub const GHOSTTY_ROW_DATA_KITTY_VIRTUAL_PLACEHOLDER: c_int = 7;

/// `GhosttyKittyGraphicsData` (kitty_graphics.h).
pub const GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR: c_int = 1;
/// `GhosttyKittyGraphicsPlacementData` (kitty_graphics.h). The keys that follow, up to 12, are
/// offset x and y, source x, y, width and height, columns, rows and z.
pub const GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IMAGE_ID: c_int = 1;
pub const GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_PLACEMENT_ID: c_int = 2;
pub const GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IS_VIRTUAL: c_int = 3;
pub const GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_X_OFFSET: c_int = 4;
pub const GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Z: c_int = 12;
/// `GhosttyKittyGraphicsImageData` (kitty_graphics.h).
pub const GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_NUMBER: c_int = 2;
pub const GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH: c_int = 3;
pub const GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT: c_int = 4;
pub const GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT: c_int = 5;
pub const GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS: c_int = 7;

/// `GhosttyString` (types.h). Borrowed from the terminal.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyString {
    pub ptr: *const u8,
    pub len: usize,
}

/// `GhosttyColorRgb` (color.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GhosttyColorRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// `GhosttyStyleColor` (style.h). `value` is the C union: a palette index in the first byte, or
/// red, green and blue.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GhosttyStyleColor {
    pub tag: u8,
    pub value: [u8; 3],
}

/// `GhosttyStyle` (style.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GhosttyStyle {
    pub fg_color: GhosttyStyleColor,
    pub bg_color: GhosttyStyleColor,
    pub underline_color: GhosttyStyleColor,
    pub flags: u16,
    pub reserved: u16,
}

/// `GhosttyTerminalModeConfig` (terminal.h). `mode` has the top bit set for ANSI modes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalModeConfig {
    pub mode: u16,
    pub value: bool,
}

/// `GhosttyTerminalScrollbar` (terminal.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GhosttyTerminalScrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

/// `GhosttyPointCoordinate` (point.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GhosttyPointCoordinate {
    pub x: u16,
    pub y: u32,
}

/// `GhosttyPoint` (point.h). The C union is 16 bytes and 8-aligned.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct GhosttyPoint {
    pub tag: c_int,
    pub _align: u32,
    pub coordinate: GhosttyPointCoordinate,
    pub _padding: u64,
}

/// `GhosttyGridRef` (grid_ref.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyGridRef {
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

/// `GhosttySelection` (selection.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttySelection {
    pub start: GhosttyGridRef,
    pub end: GhosttyGridRef,
    pub rectangle: bool,
}

/// `GhosttyTerminalScrollViewport` (terminal.h). `value` is a union of pointer-sized integers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyTerminalScrollViewport {
    /// 0 for top, 1 for bottom, 2 for a number of rows, 3 for a row, 4 for a number of prompts.
    pub tag: c_int,
    pub value: [u64; 2],
}

/// `GhosttyRenderStateRowSelection` (render.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyRenderStateRowSelection {
    pub size: usize,
    pub start_x: u16,
    pub end_x: u16,
}

/// The selection of the active screen (`const GhosttySelection *`).
pub const GHOSTTY_TERMINAL_OPT_SELECTION: c_int = 22;

/// `GhosttyCell` and `GhosttyRow` (screen.h): opaque values read with `ghostty_cell_get` and
/// `ghostty_row_get`.
pub type GhosttyCell = u64;
pub type GhosttyRow = u64;

/// Handles from kitty_graphics.h.
pub type GhosttyKittyGraphics = *mut c_void;
pub type GhosttyKittyGraphicsImage = *const c_void;
pub type GhosttyKittyGraphicsPlacementIterator = *mut c_void;

/// `GhosttyFormatterOption` (formatter.h) — keys for `ghostty_formatter_set`.
pub const GHOSTTY_FORMATTER_OPT_EMIT: c_int = 1;
pub const GHOSTTY_FORMATTER_OPT_UNWRAP: c_int = 2;
pub const GHOSTTY_FORMATTER_OPT_TRIM: c_int = 3;
/// `const GhosttySelection *`.
pub const GHOSTTY_FORMATTER_OPT_SELECTION: c_int = 4;
/// Bit flags for the terminal state emitted besides the grid (`uint32_t *`). Defaults to all.
pub const GHOSTTY_FORMATTER_OPT_EXTRAS: c_int = 5;
pub const GHOSTTY_FORMATTER_EXTRAS_ALL: u32 = 0xfff;

/// `GhosttyClipboardContent` (terminal.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyClipboardContent {
    pub mime: GhosttyString,
    pub data: GhosttyString,
}

/// `GhosttyClipboardWrite` (terminal.h).
#[repr(C)]
pub struct GhosttyClipboardWrite {
    pub location: c_int,
    pub contents: *const GhosttyClipboardContent,
    pub contents_len: usize,
    pub name: GhosttyString,
    pub granted: bool,
    pub can_remember: bool,
    pub ctx: *const c_void,
    pub reply: unsafe extern "C" fn(*const Self, *const GhosttyClipboardWriteReply),
}

/// `GhosttyClipboardWriteReply` (terminal.h).
#[repr(C)]
pub struct GhosttyClipboardWriteReply {
    pub size: usize,
    pub result: c_int,
    pub remember: bool,
}

/// `GhosttyClipboardRead` (terminal.h).
#[repr(C)]
pub struct GhosttyClipboardRead {
    pub location: c_int,
    pub mimes: *const GhosttyString,
    pub mimes_len: usize,
    pub list: bool,
    pub name: GhosttyString,
    pub granted: bool,
    pub can_remember: bool,
    pub ctx: *const c_void,
    pub reply: unsafe extern "C" fn(*const Self, *const GhosttyClipboardReadReply),
}

/// `GhosttyClipboardReadReply` (terminal.h).
#[repr(C)]
pub struct GhosttyClipboardReadReply {
    pub size: usize,
    pub result: c_int,
    pub contents: *const GhosttyClipboardContent,
    pub contents_len: usize,
    pub available: *const GhosttyString,
    pub available_len: usize,
    pub remember: bool,
}

/// `GhosttyWriter` (io.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyWriter {
    pub write: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> bool,
    pub userdata: *mut c_void,
}

/// `GhosttyMimeReader` (io.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyMimeReader {
    pub read: unsafe extern "C" fn(*mut c_void, GhosttyString, GhosttyWriter) -> bool,
    pub userdata: *mut c_void,
}

/// `GhosttyPaste` (paste.h).
#[repr(C)]
pub struct GhosttyPaste {
    pub size: usize,
    pub location: c_int,
    /// 0 for a clipboard, 1 for text.
    pub source: c_int,
    pub mimes: *const GhosttyString,
    pub mimes_len: usize,
    pub reader: GhosttyMimeReader,
    pub allow_unsafe: bool,
}

pub const GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE: c_int = 27;
pub const GHOSTTY_TERMINAL_OPT_CLIPBOARD_READ: c_int = 39;
pub const GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES: c_int = 40;
/// Where log messages of the whole process go.
pub const GHOSTTY_SYS_OPT_LOG: c_int = 3;
/// Source of secure random bytes for the whole process.
pub const GHOSTTY_SYS_OPT_RANDOM_SECURE: c_int = 4;

/// Opaque `struct GhosttyTerminalImpl` behind `GhosttyTerminal`.
#[repr(C)]
pub struct GhosttyTerminalImpl {
    _opaque: [u8; 0],
}
/// `GhosttyTerminalWriteStop` (terminal.h).
#[repr(C)]
#[derive(Default)]
pub struct GhosttyTerminalWriteStop {
    pub size: usize,
    pub consumed: usize,
    pub reached: u32,
    pub kind: c_int,
    pub introducer: c_int,
    pub end: c_int,
    pub byte: u8,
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

/// `GhosttyRenderStateData`, `...RowData`, `...RowCellsData` and `...ImageData` (render.h).
pub const GHOSTTY_RENDER_STATE_DATA_COLS: c_int = 1;
pub const GHOSTTY_RENDER_STATE_DATA_ROWS: c_int = 2;
pub const GHOSTTY_RENDER_STATE_DATA_DIRTY: c_int = 3;
pub const GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR: c_int = 4;
pub const GHOSTTY_RENDER_STATE_DATA_COLOR_BACKGROUND: c_int = 5;
pub const GHOSTTY_RENDER_STATE_DATA_COLOR_FOREGROUND: c_int = 6;
pub const GHOSTTY_RENDER_STATE_DATA_COLOR_CURSOR: c_int = 7;
pub const GHOSTTY_RENDER_STATE_DATA_COLOR_CURSOR_HAS_VALUE: c_int = 8;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE: c_int = 10;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE: c_int = 11;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING: c_int = 12;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_PASSWORD_INPUT: c_int = 13;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE: c_int = 14;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X: c_int = 15;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y: c_int = 16;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_WIDE_TAIL: c_int = 17;
pub const GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR: c_int = 22;
pub const GHOSTTY_RENDER_STATE_DATA_IMAGE_PLACEMENTS_GENERATION: c_int = 23;
pub const GHOSTTY_RENDER_STATE_DATA_OVERSCAN: c_int = 20;
pub const GHOSTTY_RENDER_STATE_OPT_OVERSCAN: c_int = 2;
pub const GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY: c_int = 1;
pub const GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION: c_int = 4;
pub const GHOSTTY_RENDER_STATE_ROW_DATA_VIEWPORT_Y: c_int = 6;
pub const GHOSTTY_RENDER_STATE_ROW_DATA_CELLS: c_int = 3;
pub const GHOSTTY_RENDER_STATE_ROW_DATA_ID: c_int = 7;
pub const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW: c_int = 1;
pub const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE: c_int = 2;
pub const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF: c_int = 4;
pub const GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID: c_int = 2;
pub const GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER: c_int = 4;

/// `GhosttyCodepointBuffer` (types.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyCodepointBuffer {
    pub ptr: *mut u32,
    pub cap: usize,
    pub len: usize,
}

unsafe extern "C" {
    pub fn ghostty_render_state_new(allocator: *const c_void, out: *mut *mut c_void) -> c_int;
    pub fn ghostty_render_state_row_iterator_new(
        allocator: *const c_void,
        out: *mut *mut c_void,
    ) -> c_int;
    pub fn ghostty_render_state_row_cells_new(
        allocator: *const c_void,
        out: *mut *mut c_void,
    ) -> c_int;
    pub fn ghostty_render_state_image_iterator_new(
        allocator: *const c_void,
        out: *mut *mut c_void,
    ) -> c_int;
    pub fn ghostty_render_state_free(handle: *mut c_void);
    pub fn ghostty_render_state_row_iterator_free(handle: *mut c_void);
    pub fn ghostty_render_state_row_cells_free(handle: *mut c_void);
    pub fn ghostty_render_state_image_iterator_free(handle: *mut c_void);
    pub fn ghostty_render_state_row_iterator_next(handle: *mut c_void) -> bool;
    pub fn ghostty_render_state_row_cells_next(handle: *mut c_void) -> bool;
    pub fn ghostty_render_state_image_iterator_next(handle: *mut c_void) -> bool;
    pub fn ghostty_render_state_get(handle: *mut c_void, data: c_int, out: *mut c_void) -> c_int;
    pub fn ghostty_render_state_row_get(
        handle: *mut c_void,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_render_state_row_cells_get(
        handle: *mut c_void,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_render_state_image_get(
        handle: *mut c_void,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_free(allocator: *const c_void, ptr: *mut u8, len: usize);
    pub fn ghostty_snapshot_decoder_new_buf(
        allocator: *const c_void,
        decoder: *mut *mut c_void,
        ptr: *const u8,
        len: usize,
    ) -> c_int;
    pub fn ghostty_snapshot_decoder_free(decoder: *mut c_void);
    pub fn ghostty_snapshot_decoder_set(
        decoder: *mut c_void,
        option: c_int,
        value: *const c_void,
    ) -> c_int;
    pub fn ghostty_snapshot_decoder_ready(
        decoder: *mut c_void,
        terminal: *mut GhosttyTerminal,
    ) -> c_int;
    pub fn ghostty_snapshot_decoder_decode(
        decoder: *mut c_void,
        terminal: *mut GhosttyTerminal,
    ) -> c_int;
    pub fn ghostty_snapshot_decoder_next(decoder: *mut c_void) -> c_int;
    pub fn ghostty_snapshot_decoder_get(
        decoder: *mut c_void,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_terminal_compress(
        terminal: GhosttyTerminal,
        mode: c_int,
        out: *mut c_int,
    ) -> c_int;
    pub fn ghostty_snapshot_encode_alloc(
        terminal: GhosttyTerminal,
        allocator: *const c_void,
        out: *mut *mut u8,
        len: *mut usize,
    ) -> c_int;
    pub fn ghostty_render_state_update(state: *mut c_void, terminal: GhosttyTerminal) -> c_int;
    pub fn ghostty_render_state_set(
        state: *mut c_void,
        option: c_int,
        value: *const c_void,
    ) -> c_int;
    pub fn ghostty_terminal_scroll_viewport(
        terminal: GhosttyTerminal,
        behavior: GhosttyTerminalScrollViewport,
    ) -> c_int;
    pub fn ghostty_render_state_clean(state: *mut c_void) -> c_int;

    /// Create a terminal. `allocator` may be NULL for the default allocator.
    pub fn ghostty_terminal_new(
        allocator: *const GhosttyAllocator,
        terminal: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> c_int;

    /// Free a terminal. NULL is a no-op.
    pub fn ghostty_terminal_free(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_paste(
        terminal: GhosttyTerminal,
        paste: *const GhosttyPaste,
        out_pasted: *mut bool,
    ) -> c_int;
    pub fn ghostty_sys_set(option: c_int, value: *const c_void) -> c_int;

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

    /// Feed raw VT bytes up to the first one that reaches a boundary in `boundaries`.
    pub fn ghostty_terminal_vt_write_until(
        terminal: GhosttyTerminal,
        data: *const u8,
        len: usize,
        boundaries: u32,
        out: *mut GhosttyTerminalWriteStop,
    ) -> c_int;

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

    /// Look up a cell. The result is valid until the terminal changes.
    pub fn ghostty_terminal_grid_ref(
        terminal: GhosttyTerminal,
        point: GhosttyPoint,
        out: *mut GhosttyGridRef,
    ) -> c_int;
    pub fn ghostty_terminal_point_from_grid_ref(
        terminal: GhosttyTerminal,
        grid_ref: *const GhosttyGridRef,
        tag: c_int,
        out: *mut GhosttyPointCoordinate,
    ) -> c_int;
    pub fn ghostty_grid_ref_cell(grid_ref: *const GhosttyGridRef, out: *mut GhosttyCell) -> c_int;
    pub fn ghostty_grid_ref_row(grid_ref: *const GhosttyGridRef, out: *mut GhosttyRow) -> c_int;
    pub fn ghostty_grid_ref_style(grid_ref: *const GhosttyGridRef, out: *mut GhosttyStyle)
    -> c_int;
    pub fn ghostty_grid_ref_graphemes(
        grid_ref: *const GhosttyGridRef,
        buf: *mut u32,
        buf_len: usize,
        out_written: *mut usize,
    ) -> c_int;
    pub fn ghostty_grid_ref_hyperlink_uri(
        grid_ref: *const GhosttyGridRef,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> c_int;
    pub fn ghostty_cell_get(cell: GhosttyCell, data: c_int, out: *mut c_void) -> c_int;
    pub fn ghostty_row_get(row: GhosttyRow, data: c_int, out: *mut c_void) -> c_int;

    pub fn ghostty_kitty_graphics_get(
        graphics: GhosttyKittyGraphics,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_image(
        graphics: GhosttyKittyGraphics,
        image_id: u32,
    ) -> GhosttyKittyGraphicsImage;
    pub fn ghostty_kitty_graphics_image_get(
        image: GhosttyKittyGraphicsImage,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_placement_iterator_new(
        allocator: *const GhosttyAllocator,
        out: *mut GhosttyKittyGraphicsPlacementIterator,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_placement_iterator_free(
        iterator: GhosttyKittyGraphicsPlacementIterator,
    );
    pub fn ghostty_kitty_graphics_placement_next(
        iterator: GhosttyKittyGraphicsPlacementIterator,
    ) -> bool;
    pub fn ghostty_kitty_graphics_placement_get(
        iterator: GhosttyKittyGraphicsPlacementIterator,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_placement_rect(
        iterator: GhosttyKittyGraphicsPlacementIterator,
        image: GhosttyKittyGraphicsImage,
        terminal: GhosttyTerminal,
        out: *mut GhosttySelection,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_placement_pixel_size(
        iterator: GhosttyKittyGraphicsPlacementIterator,
        image: GhosttyKittyGraphicsImage,
        terminal: GhosttyTerminal,
        out_width: *mut u32,
        out_height: *mut u32,
    ) -> c_int;
    pub fn ghostty_kitty_graphics_placement_grid_size(
        iterator: GhosttyKittyGraphicsPlacementIterator,
        image: GhosttyKittyGraphicsImage,
        terminal: GhosttyTerminal,
        out_cols: *mut u32,
        out_rows: *mut u32,
    ) -> c_int;
}
