//! The terminal handle: create, write, resize, settings and state.
//!
//! Ports `src/terminal/c/terminal.zig` at `vt-1.1.0`.
//!
//! A callback runs in the middle of a write, while the engine holds `&mut TerminalHandler`, and
//! may read the terminal through its handle. [`Wrapper::handler`] therefore uses the reference the
//! engine lent to the callback instead of making a second one from the stream.

use super::effects::{Bridge, Callbacks};
use super::gesture::State as GestureState;
use super::grid::Tracked;
use super::search::State as SearchState;
use super::selection::{selection_c, selection_of};
use super::snapshot::State as DecoderState;
use super::support::{get_multi, palette_c, put, setting, sized_ok};
use super::*;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::c_void;
use qwertty_term_vt::apc::Protocol;
use qwertty_term_vt::color as vt_color;
use qwertty_term_vt::compress::{self, CompressionMode, CompressionResult};
use qwertty_term_vt::kitty::storage::ImageStorage;
use qwertty_term_vt::modes::{self, Mode as EngineMode};
use qwertty_term_vt::screen::Scroll;
use qwertty_term_vt::screen::cursor::CursorStyle as EngineCursorStyle;
use qwertty_term_vt::screen::semantic::Redraw;
use qwertty_term_vt::stream::{
    Boundaries, Effects as _, EndReason, Introducer, Stream, StringKind, TerminalHandler,
};
use qwertty_term_vt::terminal::{
    CellSize, MouseShape as EngineMouseShape, MouseShiftCapture, Options, ScreenKey,
    Terminal as EngineTerminal, TerminalResize,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;

pub(super) struct Wrapper {
    stream: UnsafeCell<Stream<TerminalHandler>>,
    /// The handler lent to the callback that is running, or null.
    active: Cell<*mut TerminalHandler>,
    pub(super) callbacks: Callbacks,
    /// The allocator that the caller made the terminal with, or null.
    pub(super) allocator: *const Allocator,
    /// Tracked grid references that must be detached when the terminal is freed.
    pub(super) tracked: RefCell<HashSet<*mut Tracked>>,
    /// Searches, likewise.
    pub(super) searches: RefCell<HashSet<*mut SearchState>>,
    /// Selection gestures, likewise.
    pub(super) gestures: RefCell<HashSet<*mut GestureState>>,
    /// Snapshot decoders that still add history to this terminal, likewise.
    pub(super) decoders: RefCell<HashSet<*mut DecoderState>>,
    #[cfg(feature = "extra")]
    pub(super) extras: super::extra::Extras,
}

impl Drop for Wrapper {
    fn drop(&mut self) {
        for tracked in self.tracked.get_mut().drain() {
            // SAFETY: A reference removes itself from the set before it is freed.
            unsafe { Tracked::detach(tracked) };
        }
        for search in self.searches.get_mut().drain() {
            // SAFETY: A search removes itself from the set before it is freed.
            unsafe { SearchState::detach(search) };
        }
        for gesture in self.gestures.get_mut().drain() {
            // SAFETY: A gesture removes itself from the set before it is freed.
            unsafe { GestureState::detach(gesture) };
        }
        for decoder in self.decoders.get_mut().drain() {
            // SAFETY: A decoder removes itself from the set before it is freed.
            unsafe { DecoderState::detach(decoder) };
        }
    }
}

impl Wrapper {
    /// Exchange the engine's terminal with `other`.
    ///
    /// Everything that tracks a place in the current one is released and detached first.
    ///
    /// # Safety
    ///
    /// Nothing else may be using the terminal.
    #[cfg(feature = "extra")]
    pub(super) unsafe fn swap(&self, other: &mut EngineTerminal) {
        // SAFETY: Each of these removes itself from its set before it is freed. The rest is upheld
        // by the caller.
        unsafe {
            for tracked in self.tracked.take() {
                (*tracked).untrack();
                Tracked::detach(tracked);
            }
            for search in self.searches.take() {
                SearchState::release(search);
            }
            for gesture in self.gestures.take() {
                GestureState::release(gesture);
            }
            core::mem::swap(&mut self.handler().terminal, other);
        }
    }

    fn new(mut terminal: EngineTerminal, allocator: *const Allocator) -> Self {
        terminal.set_log(super::sys::log().clone());
        Self {
            stream: UnsafeCell::new(Stream::new(TerminalHandler::new(terminal))),
            active: Cell::new(core::ptr::null_mut()),
            callbacks: Callbacks::default(),
            allocator,
            tracked: RefCell::default(),
            searches: RefCell::default(),
            gestures: RefCell::default(),
            decoders: RefCell::default(),
            #[cfg(feature = "extra")]
            extras: super::extra::Extras::default(),
        }
    }

    /// Pick up the image decoder that is installed now.
    ///
    /// A write needs exclusive access to the terminal, so no callback is running.
    fn prepare_write(&self) {
        // SAFETY: As above, no other reference is in use.
        each_storage(unsafe { &mut self.handler().terminal }, |images| {
            images.png_decoder = sys::png_decoder();
        });
    }

    /// Drop what the engine queues for embedders that poll instead of using callbacks. Nothing
    /// here reads those queues, so they would grow for as long as the terminal lives.
    pub(super) fn finish_write(&self) {
        // SAFETY: The write has ended, so nothing else refers to the handler.
        let handler = unsafe { self.handler() };
        let replies = handler.take_output();
        debug_assert!(replies.is_empty(), "replies go to the callback or nowhere");
        handler.take_command_boundaries();
        handler.take_tmux_notifications();
        handler.take_clipboard();
    }

    /// Whether the parser is between sequences. Never true inside a callback.
    fn is_ground(&self) -> bool {
        self.idle_stream().is_some_and(Stream::is_ground)
    }

    /// The stream, unless a callback is running, when the write that made it is still using it.
    pub(super) fn idle_stream(&self) -> Option<&Stream<TerminalHandler>> {
        // SAFETY: Without a callback, nothing else refers to the stream.
        self.active
            .get()
            .is_null()
            .then(|| unsafe { &*self.stream.get() })
    }

    /// Bring the parser of a restored terminal to where the saved one stopped, partway through a
    /// sequence. Keep recording input up to `retain` bytes. Whether the parser got there.
    pub(super) fn replay(&self, input: &[u8], retain: usize) -> bool {
        self.prepare_write();
        // SAFETY: The terminal is new, so nothing else refers to it.
        let stream = unsafe { &mut *self.stream.get() };
        // Recording is needed for the check, even when it isn't kept.
        stream.set_continuation_max_bytes(if retain == 0 { input.len() } else { retain });
        stream.feed(input);
        let same = input.is_empty() || stream.continuation().is_ok_and(|now| now == input);
        if retain == 0 {
            stream.set_continuation_max_bytes(0);
        }
        self.finish_write();
        same
    }

    /// Make the handler that the engine lent to a callback reachable while `run` calls it.
    pub(super) fn lend<R>(&self, handler: &mut TerminalHandler, run: impl FnOnce() -> R) -> R {
        let before = self.active.replace(handler);
        let result = run();
        self.active.set(before);
        result
    }

    /// The handler, whether or not a callback is running.
    ///
    /// # Safety
    ///
    /// The caller must not hold another reference to the handler or the stream, other than the
    /// one the engine lent to the running callback.
    pub(super) unsafe fn handler(&self) -> &mut TerminalHandler {
        let active = self.active.get();
        // SAFETY: `active` is derived from the engine's own reference and is cleared before that
        // ends. Without a callback, nothing else borrows the stream.
        unsafe {
            if active.is_null() {
                &mut (*self.stream.get()).handler
            } else {
                &mut *active
            }
        }
    }
}

/// # Safety
///
/// `terminal` must be null or a live handle.
pub(super) unsafe fn wrapper<'a>(terminal: Terminal) -> Option<&'a Wrapper> {
    // SAFETY: Handles come from `ghostty_terminal_new`. The wrapper is only ever shared.
    unsafe { terminal.cast::<Wrapper>().as_ref() }
}

/// Borrow the engine's terminal.
///
/// # Safety
///
/// `terminal` must be null or a live handle, and the result must not outlive the C call.
pub(super) unsafe fn terminal_ref<'a>(terminal: Terminal) -> Option<&'a mut EngineTerminal> {
    // SAFETY: Upheld by the caller.
    unsafe { wrapper(terminal).map(|w| &mut w.handler().terminal) }
}

pub unsafe extern "C" fn ghostty_terminal_new(
    allocator: *const Allocator,
    terminal: *mut Terminal,
    cols: u16,
    rows: u16,
) -> Result::Type {
    if terminal.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { terminal.write(core::ptr::null_mut()) };
    if cols == 0 || rows == 0 {
        return Result::INVALID_VALUE;
    }
    let mut t = EngineTerminal::new(Options {
        cols,
        rows,
        ..Options::default()
    });
    // Resizing clears a prompt only when the shell says that it redraws it.
    t.flags.shell_redraws_prompt = Redraw::False;
    t.set_kitty_graphics_size_limit(DEFAULT_IMAGE_LIMIT);
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { install(terminal, t, allocator) };
    Result::SUCCESS
}

/// Make a handle for a terminal and connect its callbacks.
///
/// # Safety
///
/// `out` must be writable, and `allocator` null or valid for as long as the terminal.
pub(super) unsafe fn install(
    out: *mut Terminal,
    terminal: EngineTerminal,
    allocator: *const Allocator,
) {
    let w = Box::into_raw(Box::new(Wrapper::new(terminal, allocator)));
    // SAFETY: The handle was just made. The rest is upheld by the caller.
    unsafe {
        (*w).handler().set_effects(Box::new(Bridge(w)));
        out.write(w.cast());
    }
}

pub unsafe extern "C" fn ghostty_terminal_free(terminal: Terminal) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Wrapper, _>(terminal) };
}

pub unsafe extern "C" fn ghostty_terminal_vt_write(
    terminal: Terminal,
    data: *const u8,
    len: usize,
) {
    // SAFETY: Upheld by the caller.
    let (Some(w), Some(bytes)) = (unsafe { (wrapper(terminal), support::slice(data, len)) }) else {
        return;
    };
    w.prepare_write();
    // SAFETY: A write needs exclusive access to the terminal, so no callback is running. Callbacks
    // made by this write reach the handler through `active`.
    unsafe { (*w.stream.get()).feed(bytes) };
    w.finish_write();
}

pub unsafe extern "C" fn ghostty_terminal_reset(terminal: Terminal) {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(w) = wrapper(terminal) else {
            return;
        };
        let handler = w.handler();
        let held = handler.terminal.modes.get(EngineMode::SynchronizedOutput);
        handler.terminal.full_reset();
        if held {
            Bridge(w).render_hold(handler, false);
        }
    }
}

pub unsafe extern "C" fn ghostty_terminal_resize(
    terminal: Terminal,
    cols: u16,
    rows: u16,
    cell_width_px: u32,
    cell_height_px: u32,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(w) = (unsafe { wrapper(terminal) }) else {
        return Result::INVALID_VALUE;
    };
    // SAFETY: A resize needs exclusive access to the terminal.
    let handler = unsafe { w.handler() };
    let size = TerminalResize {
        cols,
        rows,
        cell_size_px: Some(CellSize {
            width: cell_width_px,
            height: cell_height_px,
        }),
    };
    match handler.resize(size) {
        Ok(()) => Result::SUCCESS,
        Err(_) => Result::INVALID_VALUE,
    }
}

pub unsafe extern "C" fn ghostty_terminal_vt_write_until(
    terminal: Terminal,
    data: *const u8,
    len: usize,
    boundaries: u32,
    out: *mut TerminalWriteStop,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(out) = out.as_mut() else {
            return Result::INVALID_VALUE;
        };
        if !support::sized_ok::<TerminalWriteStop>(out.size) {
            return Result::INVALID_VALUE;
        }
        *out = TerminalWriteStop {
            size: out.size,
            ..TerminalWriteStop::default()
        };
        let input = match support::slice(data, len) {
            Some(input) => input,
            None if len == 0 => &[],
            None => return Result::INVALID_VALUE,
        };
        let (Some(w), Some(wanted)) = (
            wrapper(terminal),
            Boundaries::from_bits(boundaries).filter(|_| boundaries != 0),
        ) else {
            return Result::INVALID_VALUE;
        };
        w.prepare_write();
        let stop = (*w.stream.get()).feed_until(input, wanted);
        w.finish_write();
        let Some(stop) = stop else {
            out.consumed = len;
            return Result::NO_VALUE;
        };
        out.consumed = stop.consumed;
        out.reached = stop.reached.bits();
        let kind = |kind| match kind {
            StringKind::Apc => TerminalStringKind::APC,
            StringKind::Dcs => TerminalStringKind::DCS,
            StringKind::Osc => TerminalStringKind::OSC,
        };
        if let Some(start) = stop.start {
            out.kind = kind(start.kind);
            out.introducer = match start.introducer {
                Introducer::Esc => TerminalStringIntroducer::ESC,
                Introducer::C1 => TerminalStringIntroducer::C1,
            };
            out.byte = start.byte;
        }
        // A byte that ends one string and starts another reports the kind that ended.
        if let Some(end) = stop.end {
            out.kind = kind(end.kind);
            out.end = match end.reason {
                EndReason::StEsc => TerminalStringEnd::ST_ESC,
                EndReason::StC1 => TerminalStringEnd::ST_C1,
                EndReason::Cancelled => TerminalStringEnd::CANCELLED,
                EndReason::Aborted => TerminalStringEnd::ABORTED,
                EndReason::Bel => TerminalStringEnd::BEL,
            };
            out.byte = end.byte;
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_terminal_scroll_viewport(
    terminal: Terminal,
    behavior: TerminalScrollViewport,
) -> Result::Type {
    use TerminalScrollViewportTag as T;
    // SAFETY: Every field of the union is plain bytes, and `tag` says which one is meant.
    let scroll = unsafe {
        match behavior.tag {
            T::TOP => Scroll::Top,
            T::BOTTOM => Scroll::Active,
            T::DELTA => Scroll::DeltaRow(behavior.value.delta),
            T::ROW => Scroll::Row(behavior.value.row),
            T::DELTA_PROMPT => Scroll::DeltaPrompt(behavior.value.delta_prompt),
            _ => return Result::INVALID_VALUE,
        }
    };
    // SAFETY: Upheld by the caller.
    let Some(t) = (unsafe { terminal_ref(terminal) }) else {
        return Result::INVALID_VALUE;
    };
    t.screen_mut().scroll(scroll);
    Result::SUCCESS
}

/// Change the image settings of every screen.
fn each_storage(t: &mut EngineTerminal, mut change: impl FnMut(&mut ImageStorage)) {
    for key in [ScreenKey::Primary, ScreenKey::Alternate] {
        if let Some(screen) = t.screens.get_mut(key) {
            change(&mut screen.kitty_images);
        }
    }
}

/// The mode a C config names, if the engine knows it.
fn mode_of(mode: Mode) -> Option<EngineMode> {
    let tag = basic::mode_tag(mode);
    modes::mode_from_int(tag.value, tag.ansi)
}

pub unsafe extern "C" fn ghostty_terminal_set(
    terminal: Terminal,
    option: TerminalOption::Type,
    value: *const c_void,
) -> Result::Type {
    use TerminalOption as O;
    if option == O::INVALID {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Upheld by the caller.
    let Some(w) = (unsafe { wrapper(terminal) }) else {
        return Result::INVALID_VALUE;
    };
    // SAFETY: Upheld by the caller.
    if unsafe { w.callbacks.set(option, value) } {
        return Result::SUCCESS;
    }
    if let O::UNKNOWN_MAX_BYTES
    | O::APC_MAX_BYTES
    | O::APC_MAX_BYTES_KITTY
    | O::GLYPH_PROTOCOL
    | O::CONTINUATION_MAX_BYTES = option
        && !w.active.get().is_null()
    {
        // These belong to the parser, which the write that made this callback is using.
        return Result::INVALID_VALUE;
    }
    if option == O::UNKNOWN_MAX_BYTES {
        // SAFETY: This option points to a `usize`. No callback is running, so nothing else refers
        // to the stream.
        unsafe {
            let max = setting::<usize>(value).unwrap_or(0);
            (*w.stream.get()).set_unknown_limits(max, max);
        }
        return Result::SUCCESS;
    }
    if option == O::CONTINUATION_MAX_BYTES {
        // SAFETY: As above.
        unsafe { (*w.stream.get()).set_continuation_max_bytes(setting(value).unwrap_or(0)) };
        return Result::SUCCESS;
    }
    if option == O::GLYPH_PROTOCOL {
        // SAFETY: This option points to a `bool`. The rest is as above.
        unsafe { (*w.stream.get()).set_glyph_protocol(setting(value).unwrap_or(false)) };
        return Result::SUCCESS;
    }
    if let O::APC_MAX_BYTES | O::APC_MAX_BYTES_KITTY = option {
        // SAFETY: As above.
        unsafe {
            let max = setting::<usize>(value);
            (*w.stream.get()).set_apc_max_bytes(Protocol::Kitty, max);
            if option == O::APC_MAX_BYTES {
                (*w.stream.get()).set_apc_max_bytes(Protocol::Glyph, max);
            }
        }
        return Result::SUCCESS;
    }
    // SAFETY: Upheld by the caller.
    let handler = unsafe { w.handler() };
    // SAFETY: Used only for options that point to a bool.
    let flag = || unsafe { setting::<bool>(value) };
    match option {
        O::TITLE_REPORT => {
            handler.set_title_reporting(flag().unwrap_or(false));
            return Result::SUCCESS;
        }
        O::XT_CHECKSUM_REPORT => {
            handler.set_xt_checksum_reporting(flag().unwrap_or(false));
            return Result::SUCCESS;
        }
        O::CLIPBOARD_WRITE_MAX_BYTES => {
            // SAFETY: This option points to a `usize`.
            handler.set_clipboard_write_max_bytes(unsafe { setting(value) });
            return Result::SUCCESS;
        }
        O::TERMINFO_NAME => {
            // SAFETY: This option points to a string, which is copied.
            let name = unsafe { setting::<String>(value).map_or(&[][..], |s| s.to_bytes()) };
            if name.len() > MAX_TERMINFO_NAME {
                return Result::INVALID_VALUE;
            }
            handler.set_terminfo_name(name);
            return Result::SUCCESS;
        }
        _ => {}
    }
    let t = &mut handler.terminal;
    // SAFETY: Each option documents the type its value points to. Strings are copied.
    let text = || unsafe { setting::<String>(value).map_or(&[][..], |s| s.to_bytes()) };
    // SAFETY: As above.
    let color = || unsafe { setting::<ColorRgb>(value) }.map(vt_color::Rgb::from);
    match option {
        O::TITLE => t.set_title(text()),
        O::PWD => t.set_pwd(text()),
        O::COLOR_FOREGROUND => {
            t.colors.foreground.default = color();
            t.flags.dirty.palette = true;
        }
        O::COLOR_BACKGROUND => {
            t.colors.background.default = color();
            t.flags.dirty.palette = true;
        }
        O::COLOR_CURSOR => {
            t.colors.cursor.default = color();
            t.flags.dirty.palette = true;
        }
        O::COLOR_PALETTE => {
            // SAFETY: This option points to 256 colors.
            let palette = unsafe { setting::<[ColorRgb; 256]>(value) };
            t.colors
                .palette
                .change_default(palette.map_or(vt_color::DEFAULT, |p| p.map(Into::into)));
            t.flags.dirty.palette = true;
        }
        O::KITTY_IMAGE_STORAGE_LIMIT => {
            // SAFETY: This option points to a `u64`.
            let limit = unsafe { setting::<u64>(value) }.map_or(DEFAULT_IMAGE_LIMIT, |v| {
                usize::try_from(v).unwrap_or(usize::MAX)
            });
            t.set_kitty_graphics_size_limit(limit);
        }
        O::KITTY_IMAGE_MEDIUM_FILE | O::KITTY_IMAGE_MEDIUM_SHARED_MEM => {
            let on = flag().unwrap_or(false);
            each_storage(t, |images| match option {
                O::KITTY_IMAGE_MEDIUM_FILE => images.image_limits.file = on,
                _ => images.image_limits.shared_memory = on,
            });
        }
        O::KITTY_IMAGE_MEDIUM_TEMP_FILE => {
            let dir = (!value.is_null())
                .then(|| PathBuf::from(OsString::from_vec(text().to_vec())).into());
            each_storage(t, |images| {
                images.image_limits.temporary_directory.clone_from(&dir);
            });
        }
        O::SELECTION if value.is_null() => t.screen_mut().clear_selection(),
        O::SELECTION => {
            // SAFETY: This option points to a selection made for this terminal.
            let Some(sel) = (unsafe { selection_of(value.cast()) }) else {
                return Result::INVALID_VALUE;
            };
            // The screen keeps the selection, so it must be the screen's own.
            let pages = &t.screen().pages;
            if !pages.pin_is_valid(sel.start()) || !pages.pin_is_valid(sel.end()) {
                return Result::INVALID_VALUE;
            }
            t.screen_mut().select(Some(sel));
        }
        O::DEFAULT_CURSOR_STYLE => {
            // SAFETY: This option points to a cursor style.
            let style = match unsafe { setting(value) }.unwrap_or(CursorStyle::BLOCK) {
                CursorStyle::BAR => EngineCursorStyle::Bar,
                CursorStyle::BLOCK => EngineCursorStyle::Block,
                CursorStyle::UNDERLINE => EngineCursorStyle::Underline,
                CursorStyle::BLOCK_HOLLOW => EngineCursorStyle::BlockHollow,
                _ => return Result::INVALID_VALUE,
            };
            t.set_default_cursor_style(style);
        }
        O::DEFAULT_CURSOR_BLINK => t.set_default_cursor_blink(Some(flag().unwrap_or(false))),
        O::SCROLLBACK_MAX_BYTES | O::SCROLLBACK_MAX_LINES => {
            // SAFETY: These options point to a `usize`.
            let max = unsafe { setting::<usize>(value) };
            let Some(primary) = t.screens.get_mut(ScreenKey::Primary) else {
                return Result::INVALID_VALUE;
            };
            if option == O::SCROLLBACK_MAX_LINES {
                primary.pages.set_max_lines(max);
            } else {
                let max = max.or(Options::default().max_scrollback_bytes);
                primary.pages.set_max_bytes(max);
                primary.no_scrollback = max == Some(0);
                if primary.no_scrollback {
                    primary.erase_history(None);
                }
            }
            // Dropping history can drop image placements with it.
            primary.kitty_images.mark_dirty();
        }
        O::RESIZE_PULL_SCROLLBACK => t.flags.resize_pull_scrollback = flag().unwrap_or(true),
        O::XT_CHECKSUM_EXTENSION => {
            // SAFETY: This option points to a `u8`.
            let bits = unsafe { setting::<u8>(value) }.unwrap_or(0);
            if bits > 0b1_1111 {
                return Result::INVALID_VALUE;
            }
            t.set_default_xt_checksum(bits);
        }
        O::MODE | O::MODE_DEFAULT => {
            // SAFETY: This option points to a mode config.
            let Some(config) = (unsafe { setting::<TerminalModeConfig>(value) }) else {
                return Result::INVALID_VALUE;
            };
            let Some(mode) = mode_of(config.mode) else {
                return Result::INVALID_VALUE;
            };
            if option == O::MODE {
                t.modes.set(mode, config.value);
            } else if modes::default_configurable(mode) {
                t.modes.set_default(mode, config.value);
            } else {
                return Result::INVALID_VALUE;
            }
        }
        _ => return Result::UNSUPPORTED,
    }
    Result::SUCCESS
}

/// The longest name for `XTGETTCAP` queries, as in the C library.
const MAX_TERMINFO_NAME: usize = 128;

/// The library's default is lower than the 320 MB the app uses.
pub(super) const DEFAULT_IMAGE_LIMIT: usize = 10 * 1000 * 1000;

pub unsafe extern "C" fn ghostty_terminal_get(
    terminal: Terminal,
    data: TerminalData::Type,
    out: *mut c_void,
) -> Result::Type {
    use TerminalData as D;
    if out.is_null() || data == D::INVALID {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Upheld by the caller.
    let Some(w) = (unsafe { wrapper(terminal) }) else {
        return Result::INVALID_VALUE;
    };
    if data == D::VT_GROUND {
        // SAFETY: This key's out-pointer is a bool.
        return unsafe { put(out, w.is_ground()) };
    }
    if data == D::CONTINUATION_MAX_BYTES {
        let Some(stream) = w.idle_stream() else {
            return Result::INVALID_VALUE;
        };
        // SAFETY: This key's out-pointer is a `usize`.
        return unsafe { put(out, stream.continuation_max_bytes()) };
    }
    // SAFETY: Upheld by the caller.
    let handler = unsafe { w.handler() };
    match data {
        // SAFETY: This key's out-pointer is a bool.
        D::VT_PROCESSING_ERROR => return unsafe { put(out, handler.semantic_failure) },
        // SAFETY: This key's out-pointer is a `usize`.
        D::CLIPBOARD_WRITE_MAX_BYTES => {
            return unsafe { put(out, handler.clipboard_write_max_bytes()) };
        }
        _ => {}
    }
    let t = &mut handler.terminal;
    /// Write an optional value, or report that there is none.
    unsafe fn maybe<T>(out: *mut c_void, value: Option<T>) -> Result::Type {
        match value {
            // SAFETY: Upheld by the caller.
            Some(value) => unsafe { put(out, value) },
            None => Result::NO_VALUE,
        }
    }
    let rgb = |c: Option<vt_color::Rgb>| c.map(ColorRgb::from);
    // SAFETY: Each key documents the type its out-pointer has.
    unsafe {
        match data {
            D::COLS => put(out, t.cols),
            D::ROWS => put(out, t.rows),
            D::CURSOR_X => put(out, t.screen().cursor.x),
            D::CURSOR_Y => put(out, t.screen().cursor.y),
            D::CURSOR_PENDING_WRAP => put(out, t.screen().cursor.pending_wrap),
            D::ACTIVE_SCREEN => put(
                out,
                match t.screens.active_key() {
                    ScreenKey::Primary => TerminalScreen::PRIMARY,
                    ScreenKey::Alternate => TerminalScreen::ALTERNATE,
                },
            ),
            D::CURSOR_VISIBLE => put(out, t.modes.get(EngineMode::CursorVisible)),
            D::KITTY_KEYBOARD_FLAGS => put(out, t.screen().kitty_keyboard.current().int()),
            D::SCROLLBAR => {
                let bar = t.screen_mut().pages.scrollbar();
                put(
                    out,
                    TerminalScrollbar {
                        total: bar.total as u64,
                        offset: bar.offset as u64,
                        len: bar.len as u64,
                    },
                )
            }
            D::CURSOR_SGR_STYLE => put(out, basic::style_c(&t.screen().cursor.style)),
            D::MOUSE_TRACKING => put(
                out,
                [
                    EngineMode::MouseEventX10,
                    EngineMode::MouseEventNormal,
                    EngineMode::MouseEventButton,
                    EngineMode::MouseEventAny,
                ]
                .into_iter()
                .any(|m| t.modes.get(m)),
            ),
            D::MOUSE_SHAPE => put(out, mouse_shape(t.mouse_shape)),
            D::MOUSE_SHIFT_CAPTURE => match t.flags.mouse_shift_capture {
                MouseShiftCapture::Null => Result::NO_VALUE,
                MouseShiftCapture::False => put(out, false),
                MouseShiftCapture::True => put(out, true),
            },
            D::TITLE => put(out, String::from(t.get_title().unwrap_or_default())),
            D::PWD => put(out, String::from(t.get_pwd().unwrap_or_default())),
            D::TOTAL_ROWS => put(out, t.screen().pages.total_rows()),
            D::SCROLLBACK_ROWS => put(out, t.screen().pages.total_rows() - usize::from(t.rows)),
            D::WIDTH_PX => put(out, t.width_px),
            D::HEIGHT_PX => put(out, t.height_px),
            D::COLOR_FOREGROUND => maybe(out, rgb(t.colors.foreground.get())),
            D::COLOR_BACKGROUND => maybe(out, rgb(t.colors.background.get())),
            D::COLOR_CURSOR => maybe(out, rgb(t.colors.cursor.get())),
            D::COLOR_FOREGROUND_DEFAULT => maybe(out, rgb(t.colors.foreground.default)),
            D::COLOR_BACKGROUND_DEFAULT => maybe(out, rgb(t.colors.background.default)),
            D::COLOR_CURSOR_DEFAULT => maybe(out, rgb(t.colors.cursor.default)),
            D::COLOR_PALETTE => put(out, palette_c(&t.colors.palette.current)),
            D::COLOR_PALETTE_DEFAULT => put(out, palette_c(&t.colors.palette.original)),
            D::KITTY_IMAGE_STORAGE_LIMIT => put(out, t.screen().kitty_images.total_limit as u64),
            D::KITTY_IMAGE_MEDIUM_FILE => put(out, t.screen().kitty_images.image_limits.file),
            D::KITTY_IMAGE_MEDIUM_SHARED_MEM => {
                put(out, t.screen().kitty_images.image_limits.shared_memory)
            }
            D::KITTY_IMAGE_MEDIUM_TEMP_FILE => {
                let dir = t
                    .screen()
                    .kitty_images
                    .image_limits
                    .temporary_directory
                    .as_deref();
                put(
                    out,
                    String::from(dir.map_or(&[][..], |d| d.as_os_str().as_bytes())),
                )
            }
            // The functions that take this handle look up the images themselves.
            D::KITTY_GRAPHICS => put::<KittyGraphics>(out, terminal.cast()),
            D::SELECTION => maybe(out, t.screen().selection.as_ref().map(selection_c)),
            D::SCROLLBACK_MAX_BYTES | D::SCROLLBACK_MAX_LINES => {
                let primary = t.screens.get(ScreenKey::Primary);
                let max = primary.map(|s| match data {
                    D::SCROLLBACK_MAX_BYTES => s.pages.explicit_max_size(),
                    _ => s.pages.explicit_max_lines(),
                });
                maybe(out, max.filter(|max| *max != usize::MAX))
            }
            D::VIEWPORT_ACTIVE => put(out, t.screen().viewport_is_bottom()),
            D::MODE => {
                let config = out.cast::<TerminalModeConfig>();
                let Some(mode) = mode_of((*config).mode) else {
                    return Result::INVALID_VALUE;
                };
                (*config).value = t.modes.get(mode);
                Result::SUCCESS
            }
            D::CURSOR_AT_PROMPT => put(out, t.cursor_is_at_prompt()),
            D::MEMORY_USAGE => {
                let usage = out.cast::<TerminalMemoryUsage>();
                if !sized_ok::<TerminalMemoryUsage>((*usage).size) {
                    return Result::INVALID_VALUE;
                }
                let size = (*usage).size;
                put(
                    out,
                    TerminalMemoryUsage {
                        size,
                        ..memory_usage(t)
                    },
                )
            }
            D::MODIFY_OTHER_KEYS_STATE_2 => put(out, t.flags.modify_other_keys_2),
            _ => Result::UNSUPPORTED,
        }
    }
}

/// The memory each screen holds. A screen that was never used holds none.
fn memory_usage(t: &EngineTerminal) -> TerminalMemoryUsage {
    let screen = |key| {
        t.screens
            .get(key)
            .map(|s| (s.pages.memory_usage(), s.kitty_images.total_bytes as u64))
            .unwrap_or_default()
    };
    let (primary, primary_image_bytes) = screen(ScreenKey::Primary);
    let (alternate, alternate_image_bytes) = screen(ScreenKey::Alternate);
    TerminalMemoryUsage {
        compression_supported: compress::can_reclaim(),
        primary_pages: primary.pages as u64,
        primary_virtual_bytes: primary.virtual_bytes as u64,
        primary_resident_bytes: primary.resident_bytes as u64,
        primary_compressed_pages: primary.compressed_pages as u64,
        primary_compressed_bytes: primary.compressed_bytes as u64,
        primary_image_bytes,
        alternate_pages: alternate.pages as u64,
        alternate_virtual_bytes: alternate.virtual_bytes as u64,
        alternate_resident_bytes: alternate.resident_bytes as u64,
        alternate_compressed_pages: alternate.compressed_pages as u64,
        alternate_compressed_bytes: alternate.compressed_bytes as u64,
        alternate_image_bytes,
        ..TerminalMemoryUsage::default()
    }
}

pub unsafe extern "C" fn ghostty_terminal_compression_activity(
    terminal: Terminal,
    out_activity: *mut u64,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        match terminal_ref(terminal) {
            Some(t) => put(out_activity.cast(), t.compression_activity()),
            None => Result::INVALID_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_terminal_compress(
    terminal: Terminal,
    mode: TerminalCompressionMode::Type,
    out_result: *mut TerminalCompressionResult::Type,
) -> Result::Type {
    use TerminalCompressionResult as R;
    let mode = match mode {
        TerminalCompressionMode::INCREMENTAL => CompressionMode::Incremental,
        TerminalCompressionMode::FULL => CompressionMode::Full,
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), false) = (terminal_ref(terminal), out_result.is_null()) else {
            return Result::INVALID_VALUE;
        };
        let result = match t.compress(mode) {
            CompressionResult::Unsupported => R::UNSUPPORTED,
            CompressionResult::Pending => R::PENDING,
            CompressionResult::Complete => R::COMPLETE,
        };
        put(out_result.cast(), result)
    }
}

pub unsafe extern "C" fn ghostty_terminal_get_multi(
    terminal: Terminal,
    count: usize,
    keys: *const TerminalData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_terminal_get(terminal, key, out)
        })
    }
}

fn mouse_shape(shape: EngineMouseShape) -> MouseShape::Type {
    use EngineMouseShape as E;
    use MouseShape as M;
    match shape {
        E::Default => M::DEFAULT,
        E::ContextMenu => M::CONTEXT_MENU,
        E::Help => M::HELP,
        E::Pointer => M::POINTER,
        E::Progress => M::PROGRESS,
        E::Wait => M::WAIT,
        E::Cell => M::CELL,
        E::Crosshair => M::CROSSHAIR,
        E::Text => M::TEXT,
        E::VerticalText => M::VERTICAL_TEXT,
        E::Alias => M::ALIAS,
        E::Copy => M::COPY,
        E::Move => M::MOVE,
        E::NoDrop => M::NO_DROP,
        E::NotAllowed => M::NOT_ALLOWED,
        E::Grab => M::GRAB,
        E::Grabbing => M::GRABBING,
        E::AllScroll => M::ALL_SCROLL,
        E::ColResize => M::COL_RESIZE,
        E::RowResize => M::ROW_RESIZE,
        E::NResize => M::N_RESIZE,
        E::EResize => M::E_RESIZE,
        E::SResize => M::S_RESIZE,
        E::WResize => M::W_RESIZE,
        E::NeResize => M::NE_RESIZE,
        E::NwResize => M::NW_RESIZE,
        E::SeResize => M::SE_RESIZE,
        E::SwResize => M::SW_RESIZE,
        E::EwResize => M::EW_RESIZE,
        E::NsResize => M::NS_RESIZE,
        E::NeswResize => M::NESW_RESIZE,
        E::NwseResize => M::NWSE_RESIZE,
        E::ZoomIn => M::ZOOM_IN,
        E::ZoomOut => M::ZOOM_OUT,
    }
}
