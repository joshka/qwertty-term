//! The terminal handle: create, write, resize, settings and state.
//!
//! Ports `src/terminal/c/terminal.zig` at `vt-1.1.0`.
//!
//! A callback runs in the middle of a write, while the engine holds `&mut TerminalHandler`, and
//! may read the terminal through its handle. [`Wrapper::handler`] therefore uses the reference the
//! engine lent to the callback instead of making a second one from the stream.

use super::grid::Tracked;
use super::selection::{selection_c, selection_of};
use super::support::{get_multi, palette_c, put, setting};
use super::*;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::c_void;
use qwertty_term_vt::color as vt_color;
use qwertty_term_vt::kitty::storage::ImageStorage;
use qwertty_term_vt::modes::{self, Mode as EngineMode};
use qwertty_term_vt::screen::Scroll;
use qwertty_term_vt::screen::semantic::Redraw;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{
    MouseShape as EngineMouseShape, MouseShiftCapture, Options, ScreenKey,
    Terminal as EngineTerminal,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;

pub(super) struct Wrapper {
    stream: UnsafeCell<Stream<TerminalHandler>>,
    /// The handler lent to the callback that is running, or null.
    active: Cell<*mut TerminalHandler>,
    /// Tracked grid references that must be detached when the terminal is freed.
    pub(super) tracked: RefCell<HashSet<*mut Tracked>>,
}

impl Drop for Wrapper {
    fn drop(&mut self) {
        for tracked in self.tracked.get_mut().drain() {
            // SAFETY: A reference removes itself from the set before it is freed.
            unsafe { Tracked::detach(tracked) };
        }
    }
}

impl Wrapper {
    fn new(terminal: EngineTerminal) -> Self {
        Self {
            stream: UnsafeCell::new(Stream::new(TerminalHandler::new(terminal))),
            active: Cell::new(core::ptr::null_mut()),
            tracked: RefCell::default(),
        }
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
    _allocator: *const Allocator,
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
    unsafe { support::new_handle(terminal, Wrapper::new(t)) }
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
    // SAFETY: A write needs exclusive access to the terminal, so no other reference is in use.
    each_storage(unsafe { &mut w.handler().terminal }, |images| {
        images.png_decoder = sys::png_decoder();
    });
    // SAFETY: A write needs exclusive access to the terminal, so no callback is running. Callbacks
    // made by this write reach the handler through `active`.
    unsafe { (*w.stream.get()).feed(bytes) };
}

pub unsafe extern "C" fn ghostty_terminal_reset(terminal: Terminal) {
    // SAFETY: Upheld by the caller.
    if let Some(t) = unsafe { terminal_ref(terminal) } {
        t.full_reset();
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
    let Some(t) = (unsafe { terminal_ref(terminal) }) else {
        return Result::INVALID_VALUE;
    };
    if cols == 0 || rows == 0 {
        return Result::INVALID_VALUE;
    }
    t.resize(cols, rows);
    t.width_px = u32::from(cols).saturating_mul(cell_width_px);
    t.height_px = u32::from(rows).saturating_mul(cell_height_px);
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
    let Some(t) = (unsafe { terminal_ref(terminal) }) else {
        return Result::INVALID_VALUE;
    };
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
            // SAFETY: These options point to a bool.
            let on = unsafe { setting::<bool>(value) }.unwrap_or(false);
            each_storage(t, |images| match option {
                O::KITTY_IMAGE_MEDIUM_FILE => images.image_limits.file = on,
                _ => images.image_limits.shared_memory = on,
            });
        }
        O::KITTY_IMAGE_MEDIUM_TEMP_FILE => {
            let dir =
                (!value.is_null()).then(|| PathBuf::from(OsString::from_vec(text().to_vec())));
            each_storage(t, |images| {
                images.image_limits.temporary_file = dir.is_some();
                images.temporary_directory.clone_from(&dir);
            });
        }
        O::SELECTION if value.is_null() => t.screen_mut().clear_selection(),
        O::SELECTION => {
            // SAFETY: This option points to a selection made for this terminal.
            let Some(sel) = (unsafe { selection_of(value.cast()) }) else {
                return Result::INVALID_VALUE;
            };
            t.screen_mut().select(Some(sel));
        }
        O::MODE => {
            // SAFETY: This option points to a mode config.
            let Some(config) = (unsafe { setting::<TerminalModeConfig>(value) }) else {
                return Result::INVALID_VALUE;
            };
            let Some(mode) = mode_of(config.mode) else {
                return Result::INVALID_VALUE;
            };
            t.modes.set(mode, config.value);
        }
        _ => return Result::UNSUPPORTED,
    }
    Result::SUCCESS
}

/// The library's default is lower than the 320 MB the app uses.
const DEFAULT_IMAGE_LIMIT: usize = 10 * 1000 * 1000;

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
    let Some(t) = (unsafe { terminal_ref(terminal) }) else {
        return Result::INVALID_VALUE;
    };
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
                let dir = t.screen().kitty_images.temporary_directory.as_deref();
                put(
                    out,
                    String::from(dir.map_or(&[][..], |d| d.as_os_str().as_bytes())),
                )
            }
            D::KITTY_GRAPHICS => {
                let images = core::ptr::from_mut(&mut t.screen_mut().kitty_images);
                put::<KittyGraphics>(out, images.cast())
            }
            D::SELECTION => maybe(out, t.screen().selection.as_ref().map(selection_c)),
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
            D::MODIFY_OTHER_KEYS_STATE_2 => put(out, t.flags.modify_other_keys_2),
            _ => Result::UNSUPPORTED,
        }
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
