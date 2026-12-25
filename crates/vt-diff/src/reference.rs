//! Safe wrapper around the libghostty-vt reference terminal.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Arc;

use crate::case::{Case, Engine, Restore, Step, WriteStop};
use crate::ffi;
use crate::format::{self, Call, Emit, Select};
use crate::oracle::{CursorPos, Oracle, normalize_screen_text};
use crate::render::{Drawing, ImageValues, Update, UpdateLog, row_text};
use crate::setting::{Kind, Setting};
use crate::state::{
    Aspect, CELL_SIZE, CellText, ImageText, PlacementText, State, StyleColor, colors_text,
    image_ids, images_text, modes_text, reply_text, style_text, write_row,
};
use crate::view::{self, Act, Scroll};

/// The Zig-built libghostty-vt terminal, used as the reference oracle in
/// differential tests.
///
/// Single-threaded by design: the C API has no internal locking and the
/// handle is only touched from the owning thread (`!Send`/`!Sync` is
/// enforced by the raw pointer field).
///
/// Wires `GHOSTTY_TERMINAL_OPT_WRITE_PTY` so reply bytes (DECRQM, DSR/DA,
/// kitty-keyboard query, DECRQSS, ...) are captured instead of
/// being silently dropped (the library's documented default with no callback registered).
pub struct ReferenceTerminal {
    handle: ffi::GhosttyTerminal,
    /// Boxed because the callbacks hold a pointer to it, which must survive moving the terminal.
    heard: Box<Heard>,
    image_ids: Vec<u32>,
    restoring: Option<Restoring>,
}

/// A live restore into the terminal. Freed before it, as the library asks.
struct Restoring {
    decoder: *mut c_void,
    /// Borrowed by the decoder.
    _bytes: Arc<[u8]>,
}

impl Drop for Restoring {
    fn drop(&mut self) {
        // SAFETY: the decoder is live, and nothing else has its handle.
        unsafe { ffi::ghostty_snapshot_decoder_free(self.decoder) };
    }
}

/// Something for an option to point to.
static TRUE: bool = true;

/// What the callbacks were told.
#[derive(Default)]
struct Heard {
    replies: Vec<u8>,
    events: String,
}

/// The callbacks. `userdata` is the `Heard` of a live terminal, as `install_callbacks` sets up, and
/// nothing else borrows it while the terminal is written to.
mod callbacks {
    use super::*;

    /// # Safety
    ///
    /// `userdata` is as described on the module.
    unsafe fn note(userdata: *mut c_void, event: &str) {
        // SAFETY: upheld by the caller.
        let heard = unsafe { &mut *userdata.cast::<Heard>() };
        heard.events.push_str(event);
        heard.events.push('\n');
    }

    pub unsafe extern "C" fn write_pty(
        _: ffi::GhosttyTerminal,
        userdata: *mut c_void,
        data: *const u8,
        len: usize,
    ) {
        // SAFETY: see the module; `data` has `len` bytes during this call.
        unsafe {
            let heard = &mut *userdata.cast::<Heard>();
            heard
                .replies
                .extend_from_slice(std::slice::from_raw_parts(data, len));
        }
    }

    pub unsafe extern "C" fn bell(_: ffi::GhosttyTerminal, userdata: *mut c_void) {
        // SAFETY: see the module.
        unsafe { note(userdata, "bell") }
    }

    pub unsafe extern "C" fn reset(_: ffi::GhosttyTerminal, userdata: *mut c_void) {
        // SAFETY: see the module.
        unsafe { note(userdata, "reset") }
    }

    pub unsafe extern "C" fn render_hold(
        _: ffi::GhosttyTerminal,
        userdata: *mut c_void,
        held: bool,
    ) {
        // SAFETY: see the module.
        unsafe { note(userdata, &format!("hold {held}")) }
    }

    pub unsafe extern "C" fn title(terminal: ffi::GhosttyTerminal, userdata: *mut c_void) {
        let title = escaped(terminal, ffi::GHOSTTY_TERMINAL_DATA_TITLE);
        // SAFETY: see the module.
        unsafe { note(userdata, &format!("title {title}")) }
    }

    pub unsafe extern "C" fn pwd(terminal: ffi::GhosttyTerminal, userdata: *mut c_void) {
        let pwd = escaped(terminal, ffi::GHOSTTY_TERMINAL_DATA_PWD);
        // SAFETY: see the module.
        unsafe { note(userdata, &format!("pwd {pwd}")) }
    }
}

/// Read a string from a live terminal.
fn escaped(terminal: ffi::GhosttyTerminal, key: std::ffi::c_int) -> String {
    let empty = ffi::GhosttyString {
        ptr: std::ptr::null(),
        len: 0,
    };
    // SAFETY: callers pass a live terminal and a key whose type is a string.
    match read(empty, |out| unsafe {
        ffi::ghostty_terminal_get(terminal, key, out)
    }) {
        Some(s) if s.len > 0 => {
            // SAFETY: the string is valid until the terminal changes; it is copied here.
            let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
            crate::encode_escaped_stream(bytes)
        }
        _ => String::new(),
    }
}

impl ReferenceTerminal {
    /// The complete state, through a 1.1 binary snapshot.
    fn snapshot(&self) -> qwertty_term_vt::snapshot_format::State {
        let bytes = self.snapshot_bytes();
        qwertty_term_vt::snapshot_format::State::decode(&bytes)
            .expect("a reference snapshot decodes")
    }

    fn snapshot_bytes(&self) -> Vec<u8> {
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        // SAFETY: the handle is live and a null allocator is the default one.
        let result = unsafe {
            ffi::ghostty_snapshot_encode_alloc(self.handle, std::ptr::null(), &mut data, &mut len)
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "snapshot failed");
        // SAFETY: the call above returned `len` bytes at `data`, freed once after copying.
        unsafe {
            let bytes = std::slice::from_raw_parts(data, len).to_vec();
            ffi::ghostty_free(std::ptr::null(), data, len);
            bytes
        }
    }

    /// Create a terminal with the given grid size and no scrollback.
    ///
    /// Zero scrollback keeps the formatter's screen dump identical to the
    /// visible grid, which is the comparison space of the harness. Use
    /// [`ReferenceTerminal::with_scrollback`] when history matters.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_scrollback(cols, rows, 0)
    }

    /// Create a terminal with the given grid size and scrollback capacity.
    ///
    /// Despite the C header saying "lines", `max_scrollback` is a byte
    /// budget for scrollback page memory (rounded up to the page size);
    /// zero keeps no history. See docs/analysis/libghostty-vt-c-api.md.
    pub fn with_scrollback(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        assert!(cols > 0 && rows > 0, "grid dimensions must be non-zero");
        let mut handle: ffi::GhosttyTerminal = std::ptr::null_mut();
        // SAFETY: null allocator selects the default allocator; `handle`
        // is a valid out-pointer; the grid size is validated above.
        let result =
            unsafe { ffi::ghostty_terminal_new(std::ptr::null(), &mut handle, cols, rows) };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_terminal_new failed: {result}"
        );
        assert!(!handle.is_null());
        // SAFETY: handle is valid; the option reads a `size_t`.
        let result = unsafe {
            ffi::ghostty_terminal_set(
                handle,
                ffi::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                &raw const max_scrollback as *const c_void,
            )
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "setting scrollback failed");
        let continuation = 64usize << 20;
        // SAFETY: the handle is live and this option reads a `size_t`.
        let result = unsafe {
            ffi::ghostty_terminal_set(
                handle,
                ffi::GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES,
                (&raw const continuation).cast(),
            )
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "tracking input failed");
        let mut terminal = Self {
            handle,
            heard: Box::default(),
            image_ids: Vec::new(),
            restoring: None,
        };
        terminal.install_callbacks();
        terminal
    }

    /// Replace the terminal with one restored from a snapshot. A snapshot has no embedder options.
    fn restore(&mut self, restore: &Restore) {
        self.restoring = None;
        let mut decoder = std::ptr::null_mut();
        let max = 64usize << 20;
        let bytes = restore.bytes.clone();
        let mut handle: ffi::GhosttyTerminal = std::ptr::null_mut();
        // SAFETY: the bytes live as long as the decoder, and the options get the types they name.
        let result = unsafe {
            let result = ffi::ghostty_snapshot_decoder_new_buf(
                std::ptr::null(),
                &mut decoder,
                bytes.as_ptr(),
                bytes.len(),
            );
            assert_eq!(result, ffi::GHOSTTY_SUCCESS, "creating a decoder failed");
            for (option, value) in [
                (
                    ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_MAX_CONTINUATION_BYTES,
                    (&raw const max).cast(),
                ),
                (
                    ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_RETAIN_CONTINUATION,
                    (&raw const TRUE).cast(),
                ),
                (
                    ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_COMPRESS_HISTORY,
                    (&raw const restore.compress).cast::<c_void>(),
                ),
            ] {
                let result = ffi::ghostty_snapshot_decoder_set(decoder, option, value);
                assert_eq!(result, ffi::GHOSTTY_SUCCESS, "decoder option {option}");
            }
            if restore.live {
                ffi::ghostty_snapshot_decoder_ready(decoder, &mut handle)
            } else {
                ffi::ghostty_snapshot_decoder_decode(decoder, &mut handle)
            }
        };
        let restoring = Restoring {
            decoder,
            _bytes: bytes,
        };
        if result != ffi::GHOSTTY_SUCCESS {
            self.heard.events.push_str("restore failed\n");
            return;
        }
        // SAFETY: the old terminal is live, and nothing borrows it since its decoder is gone.
        unsafe { ffi::ghostty_terminal_free(self.handle) };
        self.handle = handle;
        self.restoring = restore.live.then_some(restoring);
        self.install_callbacks();
    }

    /// Read more of a live restore, noting what came.
    fn advance(&mut self, count: u32) {
        for _ in 0..count {
            let Some(Restoring { decoder, .. }) = self.restoring else {
                return;
            };
            // SAFETY: the decoder and the terminal it fills are live.
            let line = match unsafe { ffi::ghostty_snapshot_decoder_next(decoder) } {
                ffi::GHOSTTY_SUCCESS => {
                    let get = |key, initial: u64| {
                        // SAFETY: every value asked for below is an integer of at most 64 bits,
                        // and the rest of `initial` is zero.
                        read(initial, |out| unsafe {
                            ffi::ghostty_snapshot_decoder_get(decoder, key, out)
                        })
                        .expect("progress")
                    };
                    let screen = get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_SCREEN, 0);
                    match get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_KIND, 0) {
                        0 => format!(
                            "page {screen} rows {} remaining {}",
                            get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_ROWS, 0),
                            get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_REMAINING, 0)
                        ),
                        _ => format!(
                            "image {screen} {} frame {} bytes {}",
                            get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_ID, 0),
                            get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_FRAME, 0),
                            get(ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_PROGRESS_IMAGE_BYTES, 0)
                        ),
                    }
                }
                ffi::GHOSTTY_NO_VALUE => "restored".to_string(),
                _ => "restore failed".to_string(),
            };
            if line.starts_with("restore") {
                self.restoring = None;
            }
            self.heard.events.push_str(&line);
            self.heard.events.push('\n');
        }
    }

    fn compress(&mut self, full: bool) {
        let mut out = 0;
        // SAFETY: the handle is live, and `out` holds the result.
        let result =
            unsafe { ffi::ghostty_terminal_compress(self.handle, i32::from(full), &mut out) };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        let result = ["unsupported", "pending", "complete"][out as usize];
        self.heard.events.push_str(&format!("compress {result}\n"));
    }

    /// Set what every terminal here has.
    fn install_callbacks(&mut self) {
        let handle = self.handle;
        // SAFETY: the handle is live and this option reads a `bool`.
        let result = unsafe {
            ffi::ghostty_terminal_set(
                handle,
                ffi::GHOSTTY_TERMINAL_OPT_TITLE_REPORT,
                (&raw const TRUE).cast(),
            )
        };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "allowing title reports failed"
        );
        let userdata: *mut c_void = (&raw mut *self.heard).cast();
        for (option, value) in [
            (ffi::GHOSTTY_TERMINAL_OPT_USERDATA, userdata.cast_const()),
            (
                ffi::GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                callbacks::write_pty as *const c_void,
            ),
            (
                ffi::GHOSTTY_TERMINAL_OPT_BELL,
                callbacks::bell as *const c_void,
            ),
            (
                ffi::GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
                callbacks::title as *const c_void,
            ),
            (
                ffi::GHOSTTY_TERMINAL_OPT_PWD_CHANGED,
                callbacks::pwd as *const c_void,
            ),
            (
                ffi::GHOSTTY_TERMINAL_OPT_RENDER_HOLD,
                callbacks::render_hold as *const c_void,
            ),
            (
                ffi::GHOSTTY_TERMINAL_OPT_RESET,
                callbacks::reset as *const c_void,
            ),
        ] {
            // SAFETY: the handle is live, each function has the type its option names, and the
            // boxed userdata outlives the terminal (`Drop` frees the terminal first).
            let result = unsafe { ffi::ghostty_terminal_set(self.handle, option, value) };
            assert_eq!(
                result,
                ffi::GHOSTTY_SUCCESS,
                "terminal option {option} failed"
            );
        }
    }

    /// Accumulated reply bytes (DSR/DA/CPR/DECRQM/DECRQSS/kitty-keyboard
    /// query/...), in order, since construction. The Rust mirror of
    /// [`RustTerminal::output`](crate::RustTerminal::output).
    pub fn output(&self) -> &[u8] {
        &self.heard.replies
    }

    /// Feed bytes up to the first one that reaches a boundary in `boundaries`.
    pub fn feed_until(&mut self, bytes: &[u8], boundaries: u32) -> WriteStop {
        let mut stop = ffi::GhosttyTerminalWriteStop {
            size: size_of::<ffi::GhosttyTerminalWriteStop>(),
            ..Default::default()
        };
        // SAFETY: the handle is live, `bytes` is a live slice and `stop` has its size set.
        let result = unsafe {
            ffi::ghostty_terminal_vt_write_until(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
                boundaries,
                &mut stop,
            )
        };
        assert!(
            [ffi::GHOSTTY_SUCCESS, ffi::GHOSTTY_NO_VALUE].contains(&result),
            "ghostty_terminal_vt_write_until failed: {result}"
        );
        WriteStop {
            consumed: stop.consumed,
            reached: stop.reached,
            kind: stop.kind as u32,
            introducer: stop.introducer as u32,
            end: stop.end as u32,
            byte: stop.byte,
        }
    }

    /// Resize the grid with a cell size of 1x1 pixels.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.resize_with_cells(cols, rows, (1, 1));
    }

    fn resize_with_cells(&mut self, cols: u16, rows: u16, cell: (u32, u32)) {
        // SAFETY: handle is valid for the lifetime of self.
        let result =
            unsafe { ffi::ghostty_terminal_resize(self.handle, cols, rows, cell.0, cell.1) };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_terminal_resize failed: {result}"
        );
    }

    fn get_u16(&self, key: std::ffi::c_int) -> u16 {
        let mut value: u16 = 0;
        // SAFETY: handle is valid; `key` selects a u16-typed datum and
        // `value` is a valid out-pointer of that type.
        let result =
            unsafe { ffi::ghostty_terminal_get(self.handle, key, &raw mut value as *mut c_void) };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_terminal_get({key}) failed: {result}"
        );
        value
    }

    /// Number of scrollback rows (total rows minus viewport rows).
    fn get_scrollback_rows(&self) -> usize {
        // SCROLLBACK_ROWS is a `size_t *`, so read into a usize (reading it into
        // a narrower type would overflow the out-param buffer).
        let mut value: usize = 0;
        // SAFETY: handle valid; SCROLLBACK_ROWS is a size_t-typed datum.
        let result = unsafe {
            ffi::ghostty_terminal_get(
                self.handle,
                ffi::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
                &raw mut value as *mut c_void,
            )
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        value
    }

    /// Read a `bool *`-typed datum (1 byte). Using [`get_u16`](Self::get_u16)
    /// here would read an adjacent byte as garbage.
    fn get_bool(&self, key: std::ffi::c_int) -> bool {
        let mut value: bool = false;
        // SAFETY: handle is valid; `key` selects a bool-typed datum and
        // `value` is a valid out-pointer of that type.
        let result =
            unsafe { ffi::ghostty_terminal_get(self.handle, key, &raw mut value as *mut c_void) };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_terminal_get({key}) failed: {result}"
        );
        value
    }

    /// Read an enum-typed datum (ghostty C enums are `int`-width).
    fn get_enum(&self, key: std::ffi::c_int) -> std::ffi::c_int {
        let mut value: std::ffi::c_int = 0;
        // SAFETY: handle is valid; `key` selects an int-width enum datum and
        // `value` is a valid out-pointer of that type.
        let result =
            unsafe { ffi::ghostty_terminal_get(self.handle, key, &raw mut value as *mut c_void) };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_terminal_get({key}) failed: {result}"
        );
        value
    }

    /// Raw plain-text dump of the active screen (scrollback + visible grid)
    /// as produced by the libghostty-vt formatter with `trim = true`:
    /// trailing whitespace is trimmed from non-blank lines, but trailing
    /// blank lines for empty grid rows may be present.
    pub fn raw_text(&self) -> String {
        lossy(self.format(&Call::new(Emit::Plain)))
    }

    /// Styled dump of the active screen via the libghostty-vt **VT** formatter:
    /// the screen re-emitted as VT sequences INCLUDING SGR attributes. Mirror of
    /// [`RustTerminal::formatter_vt_text`](crate::RustTerminal::formatter_vt_text).
    pub fn raw_text_vt(&self) -> String {
        lossy(self.format(&Call::new(Emit::Vt)))
    }

    /// Run the libghostty-vt terminal formatter and return its output.
    fn format(&self, call: &Call) -> Vec<u8> {
        let mut formatter: ffi::GhosttyFormatter = std::ptr::null_mut();
        // SAFETY: handle is valid and outlives the formatter (freed below).
        let result = unsafe {
            ffi::ghostty_formatter_terminal_new(std::ptr::null(), &mut formatter, self.handle)
        };
        assert_eq!(
            result,
            ffi::GHOSTTY_SUCCESS,
            "ghostty_formatter_terminal_new failed: {result}"
        );

        let emit = match call.emit {
            Emit::Plain => ffi::GHOSTTY_FORMATTER_FORMAT_PLAIN,
            Emit::Vt => ffi::GHOSTTY_FORMATTER_FORMAT_VT,
            Emit::Html => ffi::GHOSTTY_FORMATTER_FORMAT_HTML,
        };
        let extras = if call.extras {
            ffi::GHOSTTY_FORMATTER_EXTRAS_ALL
        } else {
            0
        };
        let selection = call.select.map(|select| self.selection(select));
        for (option, value) in [
            (
                ffi::GHOSTTY_FORMATTER_OPT_EMIT,
                (&raw const emit).cast::<c_void>(),
            ),
            (
                ffi::GHOSTTY_FORMATTER_OPT_UNWRAP,
                (&raw const call.unwrap).cast(),
            ),
            (
                ffi::GHOSTTY_FORMATTER_OPT_TRIM,
                (&raw const call.trim).cast(),
            ),
            (
                ffi::GHOSTTY_FORMATTER_OPT_SELECTION,
                selection
                    .as_ref()
                    .map_or(std::ptr::null(), |s| std::ptr::from_ref(s).cast()),
            ),
            (
                ffi::GHOSTTY_FORMATTER_OPT_EXTRAS,
                (&raw const extras).cast(),
            ),
        ] {
            // SAFETY: formatter is valid; each value has the type its option reads.
            let result = unsafe { ffi::ghostty_formatter_set(formatter, option, value) };
            assert_eq!(
                result,
                ffi::GHOSTTY_SUCCESS,
                "formatter option {option} failed"
            );
        }

        // Query the required size, then format into an exactly-sized buffer.
        let mut needed: usize = 0;
        // SAFETY: NULL buffer queries the required size into `needed`.
        let result = unsafe {
            ffi::ghostty_formatter_format_buf(formatter, std::ptr::null_mut(), 0, &mut needed)
        };
        let text = if result == ffi::GHOSTTY_SUCCESS && needed == 0 {
            Vec::new()
        } else {
            assert_eq!(
                result,
                ffi::GHOSTTY_OUT_OF_SPACE,
                "size query returned unexpected result: {result}"
            );
            let mut buf = vec![0u8; needed];
            let mut written: usize = 0;
            // SAFETY: buf has `needed` writable bytes; the terminal is not
            // mutated between the size query and this call.
            let result = unsafe {
                ffi::ghostty_formatter_format_buf(
                    formatter,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut written,
                )
            };
            assert_eq!(
                result,
                ffi::GHOSTTY_SUCCESS,
                "ghostty_formatter_format_buf failed: {result}"
            );
            buf.truncate(written);
            buf
        };

        // SAFETY: formatter is valid and not used after this call.
        unsafe { ffi::ghostty_formatter_free(formatter) };
        text
    }
}

impl Oracle for ReferenceTerminal {
    fn feed(&mut self, bytes: &[u8]) {
        // SAFETY: handle is valid; data/len describe a live slice. The API
        // never fails on malformed input.
        unsafe { ffi::ghostty_terminal_vt_write(self.handle, bytes.as_ptr(), bytes.len()) };
    }

    fn text(&self) -> String {
        normalize_screen_text(&self.raw_text())
    }

    fn styled_text(&self) -> String {
        self.raw_text_vt()
    }

    fn cursor(&self) -> CursorPos {
        CursorPos {
            row: self.get_u16(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_Y),
            col: self.get_u16(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_X),
        }
    }

    fn term_state(&self) -> crate::TermState {
        crate::TermState {
            pending_wrap: self.get_bool(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_PENDING_WRAP),
            alt_screen: self.get_enum(ffi::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN)
                == ffi::GHOSTTY_TERMINAL_SCREEN_ALTERNATE,
            cursor_visible: self.get_bool(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE),
            mouse_tracking: self.get_bool(ffi::GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING),
            scrollback_rows: self.get_scrollback_rows(),
        }
    }
}

impl Drop for ReferenceTerminal {
    fn drop(&mut self) {
        self.restoring = None;
        // SAFETY: handle is valid; nothing borrows from it (formatters are
        // created and freed within single calls).
        unsafe { ffi::ghostty_terminal_free(self.handle) };
    }
}

impl ReferenceTerminal {
    /// Run every step, updating a render state after each.
    fn steps(case: &Case) -> (Self, ReferenceRender) {
        let mut terminal = Self::with_scrollback(case.cols, case.rows, case.scrollback);
        terminal.image_ids = image_ids(case);
        terminal.resize_with_cells(case.cols, case.rows, CELL_SIZE);
        let mut render = ReferenceRender::new();
        render.update(&terminal);
        for step in &case.steps {
            match step {
                Step::Feed(bytes) => terminal.feed(bytes),
                Step::Resize(cols, rows) => terminal.resize_with_cells(*cols, *rows, CELL_SIZE),
                Step::Set(setting) => terminal.set(*setting),
                Step::Restore(restore) => {
                    terminal.restore(restore);
                    let log = std::mem::take(&mut render.log);
                    render = ReferenceRender::new();
                    render.log = log;
                }
                Step::Advance(count) => terminal.advance(*count),
                Step::Compress { full } => terminal.compress(*full),
            }
            render.update(&terminal);
        }
        (terminal, render)
    }
}

impl Engine for ReferenceTerminal {
    fn replay(case: &Case) {
        Self::steps(case);
    }

    fn save(case: &Case) -> Vec<u8> {
        Self::steps(case).0.snapshot_bytes()
    }

    fn run(case: &Case) -> State {
        let (mut terminal, mut render) = Self::steps(case);
        let mut state = terminal.state();
        crate::hidden::record(terminal.snapshot(), &mut state);
        state.set(Aspect::Render, render.drawing().text());
        render.log.finish(&mut state);
        let cursor = terminal.cursor();
        let total = terminal
            .get(ffi::GHOSTTY_TERMINAL_DATA_TOTAL_ROWS, 0usize)
            .expect("total rows");
        let size = render.drawing().size;
        view::capture(
            &mut state,
            size,
            total,
            (usize::from(cursor.col), usize::from(cursor.row)),
            |act| {
                render.act(&mut terminal, act);
                render.update(&terminal);
                (render.log.take_dirty(), render.drawing())
            },
        );
        state
    }
}

/// Hyperlinks keep the bytes the program sent, which need not be UTF-8.
fn lossy(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Call a C getter that fills `value`. Returns `None` if it reports that there is no value.
fn read<T>(mut value: T, get: impl FnOnce(*mut c_void) -> std::ffi::c_int) -> Option<T> {
    match get(&raw mut value as *mut c_void) {
        ffi::GHOSTTY_SUCCESS => Some(value),
        ffi::GHOSTTY_NO_VALUE => None,
        result => panic!("libghostty-vt getter failed: {result}"),
    }
}

impl ReferenceTerminal {
    /// Read data whose C type is `T`.
    fn get<T>(&self, key: std::ffi::c_int, initial: T) -> Option<T> {
        // SAFETY: handle is valid and callers pass the type documented for `key`.
        read(initial, |out| unsafe {
            ffi::ghostty_terminal_get(self.handle, key, out)
        })
    }

    /// Change an option. One that does not take the value is left as it was.
    fn set(&mut self, Setting { key, value }: Setting) {
        let set = |value: *const c_void| {
            // SAFETY: the handle is live, and `value` is null or of the type `Key::kind` gives.
            let result = unsafe { ffi::ghostty_terminal_set(self.handle, key.option(), value) };
            assert!(
                [ffi::GHOSTTY_SUCCESS, ffi::GHOSTTY_INVALID_VALUE].contains(&result),
                "{key:?}"
            );
        };
        let Some(value) = value else {
            return set(std::ptr::null());
        };
        match key.kind() {
            Kind::Bool => set(std::ptr::from_ref(&(value != 0)).cast()),
            Kind::U8 => set(std::ptr::from_ref(&(value as u8)).cast()),
            Kind::Enum => set(std::ptr::from_ref(&(value as i32)).cast()),
            Kind::Size => set((&raw const value).cast()),
            Kind::Color => {
                let [_, r, g, b] = (value as u32).to_be_bytes();
                set(std::ptr::from_ref(&ffi::GhosttyColorRgb { r, g, b }).cast());
            }
            Kind::Mode(on) => {
                let mode = ffi::GhosttyTerminalModeConfig {
                    mode: value as u16,
                    value: on,
                };
                set((&raw const mode).cast());
            }
        }
    }

    /// The value of a mode, or `None` if the reference does not know it.
    fn mode(&self, value: u16, ansi: bool) -> Option<bool> {
        let mut config = ffi::GhosttyTerminalModeConfig {
            mode: value | (u16::from(ansi) << 15),
            value: false,
        };
        // SAFETY: handle is valid and `config` is the documented type.
        let result = unsafe {
            ffi::ghostty_terminal_get(
                self.handle,
                ffi::GHOSTTY_TERMINAL_DATA_MODE,
                &raw mut config as *mut c_void,
            )
        };
        (result == ffi::GHOSTTY_SUCCESS).then_some(config.value)
    }

    /// Capture every aspect of the terminal's state.
    pub fn state(&self) -> State {
        let mut state = State::default();
        let cols = usize::from(self.get_u16(ffi::GHOSTTY_TERMINAL_DATA_COLS));
        let total = self
            .get(ffi::GHOSTTY_TERMINAL_DATA_TOTAL_ROWS, 0usize)
            .expect("total rows");

        let mut cells = String::new();
        let mut rows = String::new();
        for y in 0..total {
            let start = cells.len();
            for x in 0..cols {
                let grid_ref = self.grid_ref(x, y);
                if x == 0 {
                    self.write_row_flags(y, &grid_ref, &mut rows);
                }
                cell_text(&grid_ref).write(x, &mut cells);
            }
            if cells.len() > start {
                cells.insert_str(start, &format!("{y}"));
                cells.push('\n');
            }
        }
        state.set(Aspect::Cells, cells);
        state.set(Aspect::Rows, rows);

        let cursor = self.cursor();
        let scalar = self.term_state();
        state.set(
            Aspect::Cursor,
            format!(
                "row {} col {} wrap {}",
                cursor.row, cursor.col, scalar.pending_wrap
            ),
        );
        let pen = self
            .get(
                ffi::GHOSTTY_TERMINAL_DATA_CURSOR_SGR_STYLE,
                ffi::GhosttyStyle::default(),
            )
            .expect("cursor style");
        state.set(Aspect::Pen, reference_style(&pen));
        state.set(
            Aspect::Screen,
            if scalar.alt_screen {
                "alternate"
            } else {
                "primary"
            },
        );
        let scrollbar = self
            .get(
                ffi::GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                ffi::GhosttyTerminalScrollbar::default(),
            )
            .expect("scrollbar");
        state.set(
            Aspect::Scrollback,
            format!(
                "total {total} scrollback {} scrollbar {}+{}/{}",
                scalar.scrollback_rows, scrollbar.offset, scrollbar.len, scrollbar.total
            ),
        );
        state.set(
            Aspect::Modes,
            modes_text(|value, ansi| self.mode(value, ansi)),
        );
        state.set(
            Aspect::Input,
            format!(
                "kitty {} mouse {} shape {}{}",
                self.get(ffi::GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, 0u8)
                    .expect("keyboard flags"),
                scalar.mouse_tracking,
                self.get_enum(ffi::GHOSTTY_TERMINAL_DATA_MOUSE_SHAPE),
                self.input_text()
            ),
        );
        let rgb = |c: ffi::GhosttyColorRgb| (c.r, c.g, c.b);
        let dynamic = [
            ffi::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND,
            ffi::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND,
            ffi::GHOSTTY_TERMINAL_DATA_COLOR_CURSOR,
        ]
        .map(|key| self.get(key, ffi::GhosttyColorRgb::default()).map(rgb));
        let palette = self
            .get(
                ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE,
                [ffi::GhosttyColorRgb::default(); 256],
            )
            .expect("palette");
        state.set(
            Aspect::Colors,
            colors_text(dynamic, palette.into_iter().map(rgb)),
        );
        state.set(
            Aspect::Metadata,
            format!(
                "title {}\npwd {}",
                escaped(self.handle, ffi::GHOSTTY_TERMINAL_DATA_TITLE),
                escaped(self.handle, ffi::GHOSTTY_TERMINAL_DATA_PWD)
            ),
        );
        state.set(Aspect::Reply, reply_text(self.output()));
        state.set(Aspect::Events, self.heard.events.as_str());
        state.set(Aspect::Images, self.images_text());
        let cursor = self.cursor();
        format::capture(
            &mut state,
            (cols, total),
            (usize::from(cursor.col), usize::from(cursor.row)),
            |call| self.format(call),
        );
        state
    }

    fn selection(&self, select: Select) -> ffi::GhosttySelection {
        ffi::GhosttySelection {
            start: self.grid_ref(select.start.0, select.start.1),
            end: self.grid_ref(select.end.0, select.end.1),
            rectangle: select.rectangle,
        }
    }

    fn grid_ref(&self, x: usize, y: usize) -> ffi::GhosttyGridRef {
        let mut out = ffi::GhosttyGridRef {
            node: std::ptr::null_mut(),
            x: 0,
            y: 0,
        };
        let point = ffi::GhosttyPoint {
            tag: ffi::GHOSTTY_POINT_TAG_SCREEN,
            _align: 0,
            coordinate: ffi::GhosttyPointCoordinate {
                x: x as u16,
                y: y as u32,
            },
            _padding: 0,
        };
        // SAFETY: handle is valid and `out` is the documented type.
        let result = unsafe { ffi::ghostty_terminal_grid_ref(self.handle, point, &mut out) };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "grid_ref {x},{y} failed");
        out
    }

    fn write_row_flags(&self, y: usize, grid_ref: &ffi::GhosttyGridRef, out: &mut String) {
        let mut row = 0;
        // SAFETY: the reference is live; the terminal does not change while it is used.
        let result = unsafe { ffi::ghostty_grid_ref_row(grid_ref, &mut row) };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        let flag = |key| {
            // SAFETY: these keys are documented as `bool *`.
            read(false, |out| unsafe { ffi::ghostty_row_get(row, key, out) }).expect("row flag")
        };
        // SAFETY: the semantic prompt is an int-sized enum.
        let prompt = read(0u32, |out| unsafe {
            ffi::ghostty_row_get(row, ffi::GHOSTTY_ROW_DATA_SEMANTIC_PROMPT, out)
        });
        write_row(
            y,
            flag(ffi::GHOSTTY_ROW_DATA_WRAP),
            flag(ffi::GHOSTTY_ROW_DATA_WRAP_CONTINUATION),
            prompt.expect("semantic prompt"),
            flag(ffi::GHOSTTY_ROW_DATA_KITTY_VIRTUAL_PLACEHOLDER),
            out,
        );
    }

    fn input_text(&self) -> String {
        let mut keys = crate::encoders::KeyEncoder::default();
        keys.set_from_terminal(self.handle.cast());
        let mut mouse = crate::encoders::MouseEncoder::default();
        mouse.set_from_terminal(self.handle.cast(), &crate::input::view());
        crate::input::text(|event| keys.encode(event), |event| mouse.encode(event))
    }

    fn images_text(&self) -> String {
        let Some(graphics) = self.get(
            ffi::GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS,
            std::ptr::null_mut::<c_void>(),
        ) else {
            return String::new();
        };
        let mut iterator: ffi::GhosttyKittyGraphicsPlacementIterator = std::ptr::null_mut();
        // SAFETY: a new iterator is filled from the live graphics storage, and freed below
        // before the terminal can change.
        unsafe {
            let result =
                ffi::ghostty_kitty_graphics_placement_iterator_new(std::ptr::null(), &mut iterator);
            assert_eq!(result, ffi::GHOSTTY_SUCCESS);
            let result = ffi::ghostty_kitty_graphics_get(
                graphics,
                ffi::GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR,
                &raw mut iterator as *mut c_void,
            );
            assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        }
        let mut ids: BTreeSet<u32> = self.image_ids.iter().copied().collect();
        let mut placements = Vec::new();
        // SAFETY: the iterator is live.
        while unsafe { ffi::ghostty_kitty_graphics_placement_next(iterator) } {
            let placement = self.placement(graphics, iterator);
            ids.insert(placement.image);
            placements.push(placement);
        }
        // SAFETY: not used again.
        unsafe { ffi::ghostty_kitty_graphics_placement_iterator_free(iterator) };

        let images = ids
            .into_iter()
            .filter_map(|id| {
                // SAFETY: the storage is live; a missing image is NULL.
                let image = unsafe { ffi::ghostty_kitty_graphics_image(graphics, id) };
                (!image.is_null()).then(|| image_text(id, image))
            })
            .collect();
        images_text(images, placements)
    }

    /// Read the placement the iterator is on.
    fn placement(
        &self,
        graphics: ffi::GhosttyKittyGraphics,
        iterator: ffi::GhosttyKittyGraphicsPlacementIterator,
    ) -> PlacementText {
        let get = |key| {
            // SAFETY: callers use keys documented as `uint32_t *`.
            read(0u32, |out| unsafe {
                ffi::ghostty_kitty_graphics_placement_get(iterator, key, out)
            })
            .expect("placement value")
        };
        // SAFETY: these keys are documented as `bool *` and `int32_t *`.
        let (is_virtual, z) = unsafe {
            let is_virtual = read(false, |out| {
                ffi::ghostty_kitty_graphics_placement_get(
                    iterator,
                    ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IS_VIRTUAL,
                    out,
                )
            });
            let z = read(0i32, |out| {
                ffi::ghostty_kitty_graphics_placement_get(
                    iterator,
                    ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Z,
                    out,
                )
            });
            (is_virtual.expect("virtual"), z.expect("z"))
        };
        let id = get(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IMAGE_ID);
        // Offsets, source rectangle and grid size are consecutive keys.
        let [ox, oy, sx, sy, sw, sh, columns, rows] = std::array::from_fn(|i| {
            get(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_X_OFFSET + i as std::ffi::c_int)
        });
        // SAFETY: the storage is live; a missing image is NULL.
        let image = unsafe { ffi::ghostty_kitty_graphics_image(graphics, id) };
        let mut text = PlacementText {
            image: id,
            placement: get(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_PLACEMENT_ID),
            is_virtual,
            offset: (ox, oy),
            source: [sx, sy, sw, sh],
            grid: (columns, rows),
            z,
            position: None,
            pixels: None,
            cells: None,
        };
        if image.is_null() {
            return text;
        }
        let nowhere = ffi::GhosttyGridRef {
            node: std::ptr::null_mut(),
            x: 0,
            y: 0,
        };
        let mut rect = ffi::GhosttySelection {
            start: nowhere,
            end: nowhere,
            rectangle: false,
        };
        let mut point = ffi::GhosttyPointCoordinate::default();
        let (mut a, mut b) = (0, 0);
        // SAFETY: every handle is live and every out-pointer has the documented type.
        unsafe {
            if ffi::ghostty_kitty_graphics_placement_rect(iterator, image, self.handle, &mut rect)
                == ffi::GHOSTTY_SUCCESS
                && ffi::ghostty_terminal_point_from_grid_ref(
                    self.handle,
                    &rect.start,
                    ffi::GHOSTTY_POINT_TAG_SCREEN,
                    &mut point,
                ) == ffi::GHOSTTY_SUCCESS
            {
                text.position = Some((i64::from(point.x), i64::from(point.y)));
            }
            if ffi::ghostty_kitty_graphics_placement_pixel_size(
                iterator,
                image,
                self.handle,
                &mut a,
                &mut b,
            ) == ffi::GHOSTTY_SUCCESS
            {
                text.pixels = Some((a, b));
            }
            if ffi::ghostty_kitty_graphics_placement_grid_size(
                iterator,
                image,
                self.handle,
                &mut a,
                &mut b,
            ) == ffi::GHOSTTY_SUCCESS
            {
                text.cells = Some((a, b));
            }
        }
        text
    }
}

fn image_text(id: u32, image: ffi::GhosttyKittyGraphicsImage) -> ImageText {
    let get = |key| {
        // SAFETY: callers use keys documented as 32-bit values.
        read(0u32, |out| unsafe {
            ffi::ghostty_kitty_graphics_image_get(image, key, out)
        })
        .expect("image value")
    };
    let empty = ffi::GhosttyString {
        ptr: std::ptr::null(),
        len: 0,
    };
    // SAFETY: the pixels are documented as `GhosttyString *`, valid until the terminal changes.
    let data = unsafe {
        read(empty, |out| {
            ffi::ghostty_kitty_graphics_image_get(
                image,
                ffi::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS,
                out,
            )
        })
        .filter(|s| s.len > 0)
        .map(|s| std::slice::from_raw_parts(s.ptr, s.len).to_vec())
        .unwrap_or_default()
    };
    ImageText {
        id,
        number: get(ffi::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_NUMBER),
        size: (
            get(ffi::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH),
            get(ffi::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT),
        ),
        format: get(ffi::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT),
        data,
    }
}

fn cell_text(grid_ref: &ffi::GhosttyGridRef) -> CellText {
    let mut cell = 0;
    // SAFETY: the reference is live; the terminal does not change while it is used.
    let result = unsafe { ffi::ghostty_grid_ref_cell(grid_ref, &mut cell) };
    assert_eq!(result, ffi::GHOSTTY_SUCCESS);
    if cell == 0 {
        return CellText::default();
    }
    let mut style = ffi::GhosttyStyle::default();
    // SAFETY: the reference is live and `style` is the documented type.
    let result = unsafe { ffi::ghostty_grid_ref_style(grid_ref, &mut style) };
    assert_eq!(result, ffi::GHOSTTY_SUCCESS);
    let graphemes = || {
        let mut buf = [0u32; 256];
        let mut len = 0;
        // SAFETY: `buf` has room for `buf.len()` codepoints.
        let result = unsafe {
            ffi::ghostty_grid_ref_graphemes(grid_ref, buf.as_mut_ptr(), buf.len(), &mut len)
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        buf[..len].to_vec()
    };
    let link = || {
        let mut buf = vec![0u8; 4096];
        let mut len = 0;
        // SAFETY: `buf` has room for `buf.len()` bytes.
        let result = unsafe {
            ffi::ghostty_grid_ref_hyperlink_uri(grid_ref, buf.as_mut_ptr(), buf.len(), &mut len)
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "URI over 4096 bytes?");
        buf.truncate(len);
        buf
    };
    raw_cell_text(cell, &style, graphemes, link)
}

/// Print a cell. `graphemes` and `link` are called only for a cell that has them.
fn raw_cell_text(
    cell: ffi::GhosttyCell,
    style: &ffi::GhosttyStyle,
    graphemes: impl FnOnce() -> Vec<u32>,
    link: impl FnOnce() -> Vec<u8>,
) -> CellText {
    let number = |key| {
        // SAFETY: callers use keys documented as 32-bit values or int-sized enums.
        read(0u32, |out| unsafe { ffi::ghostty_cell_get(cell, key, out) }).expect("cell value")
    };
    let flag = |key| {
        // SAFETY: callers use keys documented as `bool *`.
        read(false, |out| unsafe {
            ffi::ghostty_cell_get(cell, key, out)
        })
        .expect("cell flag")
    };
    let content = number(ffi::GHOSTTY_CELL_DATA_CONTENT_TAG);
    let value = match content {
        2 => {
            // SAFETY: a palette index is one byte.
            let index = read(0u8, |out| unsafe {
                ffi::ghostty_cell_get(cell, ffi::GHOSTTY_CELL_DATA_COLOR_PALETTE, out)
            });
            vec![u32::from(index.expect("palette index"))]
        }
        3 => {
            // SAFETY: documented as `GhosttyColorRgb *`.
            let c = read(ffi::GhosttyColorRgb::default(), |out| unsafe {
                ffi::ghostty_cell_get(cell, ffi::GHOSTTY_CELL_DATA_COLOR_RGB, out)
            })
            .expect("cell color");
            vec![u32::from(c.r), u32::from(c.g), u32::from(c.b)]
        }
        1 => graphemes(),
        _ => vec![number(ffi::GHOSTTY_CELL_DATA_CODEPOINT)],
    };
    CellText {
        content,
        value,
        wide: number(ffi::GHOSTTY_CELL_DATA_WIDE),
        protected: flag(ffi::GHOSTTY_CELL_DATA_PROTECTED),
        semantic: number(ffi::GHOSTTY_CELL_DATA_SEMANTIC_CONTENT),
        style: reference_style(style),
        link: flag(ffi::GHOSTTY_CELL_DATA_HAS_HYPERLINK).then(link),
    }
}

fn reference_style(style: &ffi::GhosttyStyle) -> String {
    let color = |c: ffi::GhosttyStyleColor| match c.tag {
        0 => StyleColor::None,
        1 => StyleColor::Palette(c.value[0]),
        _ => StyleColor::Rgb(c.value[0], c.value[1], c.value[2]),
    };
    style_text(
        color(style.fg_color),
        color(style.bg_color),
        color(style.underline_color),
        style.flags,
    )
}

/// The reference's render state, updated by [`ReferenceTerminal::run`] after every step.
struct ReferenceRender {
    state: *mut c_void,
    rows: *mut c_void,
    cells: *mut c_void,
    images: *mut c_void,
    log: UpdateLog,
}

impl ReferenceRender {
    fn new() -> Self {
        let make = |new: unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32| {
            let mut handle = std::ptr::null_mut();
            // SAFETY: a null allocator is the default one, and `handle` outlives the call.
            let result = unsafe { new(std::ptr::null(), &mut handle) };
            assert_eq!(result, ffi::GHOSTTY_SUCCESS);
            handle
        };
        Self {
            state: make(ffi::ghostty_render_state_new),
            rows: make(ffi::ghostty_render_state_row_iterator_new),
            cells: make(ffi::ghostty_render_state_row_cells_new),
            images: make(ffi::ghostty_render_state_image_iterator_new),
            log: UpdateLog::default(),
        }
    }

    fn get<T>(&self, key: i32, initial: T) -> T {
        // SAFETY: callers pass the type that `render.h` documents for the key.
        read(initial, |out| unsafe {
            ffi::ghostty_render_state_get(self.state, key, out)
        })
        .expect("render state value")
    }

    /// Go to the next row, returning whether there is one.
    fn next_row(&self) -> bool {
        // SAFETY: the iterator is live, and the state has not changed since it was filled.
        unsafe { ffi::ghostty_render_state_row_iterator_next(self.rows) }
    }

    fn row<T>(&self, key: i32, initial: T) -> T {
        // SAFETY: as `get`, for the row that `next_row` moved to.
        read(initial, |out| unsafe {
            ffi::ghostty_render_state_row_get(self.rows, key, out)
        })
        .expect("render row value")
    }

    fn update(&mut self, terminal: &ReferenceTerminal) {
        // SAFETY: both handles are live.
        let result = unsafe { ffi::ghostty_render_state_update(self.state, terminal.handle) };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        self.get(ffi::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, self.rows);
        let mut rows = Vec::new();
        while self.next_row() {
            rows.push((
                self.row(ffi::GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY, false),
                self.row(ffi::GHOSTTY_RENDER_STATE_ROW_DATA_ID, [0; 2]),
            ));
        }
        self.log.push(Update {
            dirty: self.get(ffi::GHOSTTY_RENDER_STATE_DATA_DIRTY, 0),
            rows,
            images: self.get(
                ffi::GHOSTTY_RENDER_STATE_DATA_IMAGE_PLACEMENTS_GENERATION,
                0,
            ),
        });
        // SAFETY: the handle is live.
        let result = unsafe { ffi::ghostty_render_state_clean(self.state) };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
    }

    fn act(&self, terminal: &mut ReferenceTerminal, act: Act) {
        let handle = terminal.handle;
        let result = match act {
            Act::Overscan(above, below) => {
                let overscan = [above, below];
                let key = ffi::GHOSTTY_RENDER_STATE_OPT_OVERSCAN;
                // SAFETY: the key takes two `uint16_t`.
                unsafe {
                    ffi::ghostty_render_state_set(self.state, key, (&raw const overscan).cast())
                }
            }
            Act::Select(select) => {
                let selection = select.map(|select| terminal.selection(select));
                let value = selection
                    .as_ref()
                    .map_or(std::ptr::null(), std::ptr::from_ref);
                let key = ffi::GHOSTTY_TERMINAL_OPT_SELECTION;
                // SAFETY: the key takes a selection made since the terminal last changed, or null.
                unsafe { ffi::ghostty_terminal_set(handle, key, value.cast()) }
            }
            Act::Scroll(scroll) => {
                let (tag, value) = match scroll {
                    Scroll::Top => (0, 0),
                    Scroll::Bottom => (1, 0),
                    Scroll::Delta(n) => (2, n as u64),
                    Scroll::Row(n) => (3, n as u64),
                    Scroll::Prompt(n) => (4, n as u64),
                };
                let value = [value, 0];
                let behavior = ffi::GhosttyTerminalScrollViewport { tag, value };
                // SAFETY: the handle is live and `value` is what `tag` calls for.
                unsafe { ffi::ghostty_terminal_scroll_viewport(handle, behavior) }
            }
            Act::Feed(bytes) => return terminal.feed(bytes),
            Act::Resize(cols, rows) => return terminal.resize_with_cells(cols, rows, CELL_SIZE),
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS, "{act:?}");
    }

    fn drawing(&self) -> Drawing {
        let mut rows = String::new();
        self.get(ffi::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, self.rows);
        while self.next_row() {
            self.row(ffi::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, self.cells);
            let mut cells = String::new();
            let mut x = 0;
            // SAFETY: the cells were filled from the current row of an unchanged state.
            while unsafe { ffi::ghostty_render_state_row_cells_next(self.cells) } {
                self.cell().write(x, &mut cells);
                x += 1;
            }
            let selected = ffi::GhosttyRenderStateRowSelection {
                size: size_of::<ffi::GhosttyRenderStateRowSelection>(),
                start_x: 0,
                end_x: 0,
            };
            // SAFETY: the key is documented as this sized struct.
            let selected = read(selected, |out| unsafe {
                let key = ffi::GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION;
                ffi::ghostty_render_state_row_get(self.rows, key, out)
            });
            rows.push_str(&row_text(
                self.row(ffi::GHOSTTY_RENDER_STATE_ROW_DATA_VIEWPORT_Y, 0i32),
                &cells,
                selected.map(|s| (s.start_x, s.end_x)),
            ));
        }
        let rgb = |c: ffi::GhosttyColorRgb| (c.r, c.g, c.b);
        let color = |key| rgb(self.get(key, ffi::GhosttyColorRgb::default()));
        let has_cursor = self.get(
            ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE,
            false,
        );
        let has_color = self.get(ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_CURSOR_HAS_VALUE, false);
        Drawing {
            size: (
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_COLS, 0),
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_ROWS, 0),
            ),
            overscan: self
                .get(ffi::GHOSTTY_RENDER_STATE_DATA_OVERSCAN, [0u16; 2])
                .into(),
            cursor: has_cursor.then(|| {
                (
                    self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X, 0),
                    self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y, 0),
                    self.get(
                        ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_WIDE_TAIL,
                        false,
                    ),
                )
            }),
            cursor_look: (
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE, 0),
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE, false),
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING, false),
                self.get(ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_PASSWORD_INPUT, false),
            ),
            foreground: color(ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_FOREGROUND),
            background: color(ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_BACKGROUND),
            cursor_color: has_color.then(|| color(ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_CURSOR)),
            rows,
            images: self.images(),
        }
    }

    /// The current cell of the current row.
    fn cell(&self) -> CellText {
        let get = |key, out| {
            // SAFETY: callers pass the type that `render.h` documents for the key.
            unsafe { ffi::ghostty_render_state_row_cells_get(self.cells, key, out) }
        };
        let raw = read(0u64, |out| {
            get(ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, out)
        })
        .expect("raw cell");
        if raw == 0 {
            return CellText::default();
        }
        let style = read(ffi::GhosttyStyle::default(), |out| {
            get(ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, out)
        });
        let graphemes = || {
            let mut points = [0u32; 256];
            let buffer = ffi::GhosttyCodepointBuffer {
                ptr: points.as_mut_ptr(),
                cap: points.len(),
                len: 0,
            };
            let len = read(buffer, |out| {
                get(ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF, out)
            })
            .expect("graphemes")
            .len;
            points[..len].to_vec()
        };
        // The render state has no URI, only whether there is one.
        raw_cell_text(raw, &style.expect("cell style"), graphemes, Vec::new)
    }

    fn images(&self) -> Vec<(u32, ImageValues)> {
        self.get(ffi::GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, self.images);
        let mut images = Vec::new();
        // SAFETY: the iterator is live and was filled from an unchanged state.
        while unsafe { ffi::ghostty_render_state_image_iterator_next(self.images) } {
            let value = |key| {
                // SAFETY: these keys are all documented as 32-bit values.
                read(0u32, |out| unsafe {
                    ffi::ghostty_render_state_image_get(self.images, key, out)
                })
                .expect("image value")
            };
            let mut values = [0; 16];
            for (key, slot) in (ffi::GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER..).zip(&mut values) {
                *slot = match key {
                    // The z-index, column and row are signed.
                    5..=7 => i64::from(value(key) as i32),
                    _ => i64::from(value(key)),
                };
            }
            images.push((value(ffi::GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID), values));
        }
        images
    }
}

impl Drop for ReferenceRender {
    fn drop(&mut self) {
        // SAFETY: each handle came from the matching `_new` and is not used again.
        unsafe {
            ffi::ghostty_render_state_image_iterator_free(self.images);
            ffi::ghostty_render_state_row_cells_free(self.cells);
            ffi::ghostty_render_state_row_iterator_free(self.rows);
            ffi::ghostty_render_state_free(self.state);
        }
    }
}
