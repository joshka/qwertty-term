//! Terminal contents as plain text, VT sequences or HTML.
//!
//! Ports `src/terminal/c/formatter.zig` at `vt-1.1.0`.

use super::selection::{selection_c, selection_of};
use super::support::{self, fill_alloc, put, setting, write_all};
use super::terminal::terminal_ref;
use super::*;
use core::ffi::c_void;
use qwertty_term_vt::formatter::{
    Content, Format, FormatOpt, Options, Output, ScreenExtra, TerminalExtra, TerminalFormatter,
};

/// The value behind a `Formatter` handle.
struct State {
    /// Outlives this, as the caller promises.
    terminal: Terminal,
    opts: Options,
    content: Content,
    extra: TerminalExtra,
}

impl State {
    /// # Safety
    ///
    /// The terminal must be alive, and any selection must still be valid in it.
    unsafe fn format(&self) -> Option<Vec<u8>> {
        // SAFETY: Upheld by the caller.
        let terminal = unsafe { terminal_ref(self.terminal) }?;
        let mut formatter = TerminalFormatter::new(terminal, &self.opts);
        formatter.content = self.content;
        formatter.extra = self.extra;
        let mut out = Output::new();
        formatter.format(&mut out);
        Some(out.into_bytes())
    }
}

/// # Safety
///
/// `formatter` must be null or a live handle that nothing else is using.
unsafe fn state<'a>(formatter: Formatter) -> Option<&'a mut State> {
    // SAFETY: Upheld by the caller.
    unsafe { formatter.cast::<State>().as_mut() }
}

/// The booleans in the order of the `GHOSTTY_FORMATTER_EXTRA_*` bits.
fn extra_bits(e: &mut TerminalExtra) -> [&mut bool; 12] {
    [
        &mut e.palette,
        &mut e.modes,
        &mut e.scrolling_region,
        &mut e.tabstops,
        &mut e.pwd,
        &mut e.keyboard,
        &mut e.screen.cursor,
        &mut e.screen.style,
        &mut e.screen.hyperlink,
        &mut e.screen.protection,
        &mut e.screen.kitty_keyboard,
        &mut e.screen.charsets,
    ]
}

fn extra_of(bits: u32) -> Option<TerminalExtra> {
    if bits >> 12 != 0 {
        return None;
    }
    let mut extra = TerminalExtra {
        screen: ScreenExtra::none(),
        ..TerminalExtra::none()
    };
    for (i, flag) in extra_bits(&mut extra).into_iter().enumerate() {
        *flag = bits & (1 << i) != 0;
    }
    Some(extra)
}

pub unsafe extern "C" fn ghostty_formatter_terminal_new(
    _allocator: *const Allocator,
    formatter: *mut Formatter,
    terminal: Terminal,
) -> Result::Type {
    if formatter.is_null() {
        return Result::INVALID_VALUE;
    }
    if terminal.is_null() {
        // SAFETY: Checked for null above; upheld by the caller.
        unsafe { formatter.write(core::ptr::null_mut()) };
        return Result::INVALID_VALUE;
    }
    let state = State {
        terminal,
        opts: Options::plain(),
        content: Content::All,
        extra: TerminalExtra::styles(),
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(formatter, state) }
}

pub unsafe extern "C" fn ghostty_formatter_free(formatter: Formatter) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<State, _>(formatter) }
}

pub unsafe extern "C" fn ghostty_formatter_set(
    formatter: Formatter,
    option: FormatterOption::Type,
    value: *const c_void,
) -> Result::Type {
    use FormatterOption as O;
    let defaults = Options::plain();
    // SAFETY: The caller passes a live handle, and a value of the type the option documents.
    unsafe {
        match (option, state(formatter)) {
            (O::INVALID, _) => return Result::INVALID_VALUE,
            (O::EMIT | O::UNWRAP | O::TRIM | O::SELECTION | O::EXTRAS, None) => {
                return Result::INVALID_VALUE;
            }
            (O::EMIT, Some(s)) => {
                s.opts.emit = match setting::<FormatterFormat::Type>(value) {
                    None => defaults.emit,
                    Some(FormatterFormat::PLAIN) => FormatOpt(Format::Plain),
                    Some(FormatterFormat::VT) => FormatOpt(Format::Vt),
                    Some(FormatterFormat::HTML) => FormatOpt(Format::Html),
                    Some(_) => return Result::INVALID_VALUE,
                };
            }
            (O::UNWRAP, Some(s)) => s.opts.unwrap = setting(value).unwrap_or(defaults.unwrap),
            (O::TRIM, Some(s)) => s.opts.trim = setting(value).unwrap_or(defaults.trim),
            (O::SELECTION, Some(s)) => {
                s.content = if value.is_null() {
                    Content::All
                } else {
                    match selection_of(value.cast()) {
                        Some(selection) => Content::Selection(selection),
                        None => return Result::INVALID_VALUE,
                    }
                };
            }
            (O::EXTRAS, Some(s)) => {
                s.extra = match setting(value) {
                    None => TerminalExtra::styles(),
                    Some(bits) => match extra_of(bits) {
                        Some(extra) => extra,
                        None => return Result::INVALID_VALUE,
                    },
                };
            }
            _ => return Result::UNSUPPORTED,
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_formatter_get(
    formatter: Formatter,
    option: FormatterOption::Type,
    out: *mut c_void,
) -> Result::Type {
    use FormatterOption as O;
    // SAFETY: The caller passes a live handle, and a pointer to the type the option documents.
    unsafe {
        match (option, state(formatter)) {
            (O::INVALID, _) => Result::INVALID_VALUE,
            (O::EMIT | O::UNWRAP | O::TRIM | O::SELECTION | O::EXTRAS, None) => {
                Result::INVALID_VALUE
            }
            (O::EMIT, Some(s)) => put(
                out,
                match s.opts.emit.0 {
                    Format::Plain => FormatterFormat::PLAIN,
                    Format::Vt => FormatterFormat::VT,
                    Format::Html => FormatterFormat::HTML,
                },
            ),
            (O::UNWRAP, Some(s)) => put(out, s.opts.unwrap),
            (O::TRIM, Some(s)) => put(out, s.opts.trim),
            (O::SELECTION, Some(_)) if out.is_null() => Result::INVALID_VALUE,
            (O::SELECTION, Some(s)) => match &s.content {
                Content::Selection(selection) => put(out, selection_c(selection)),
                _ => Result::NO_VALUE,
            },
            (O::EXTRAS, Some(s)) => {
                let bits = extra_bits(&mut s.extra)
                    .into_iter()
                    .enumerate()
                    .fold(0u32, |bits, (i, flag)| bits | (u32::from(*flag) << i));
                put(out, bits)
            }
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_formatter_format(
    formatter: Formatter,
    writer: Writer,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(bytes) = state(formatter).and_then(|s| s.format()) else {
            return Result::INVALID_VALUE;
        };
        write_all(&bytes, writer)
    }
}

pub unsafe extern "C" fn ghostty_formatter_format_buf(
    formatter: Formatter,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(bytes) = state(formatter).and_then(|s| s.format()) else {
            return Result::INVALID_VALUE;
        };
        support::fill(&bytes, buf, buf_len, out_written)
    }
}

pub unsafe extern "C" fn ghostty_formatter_format_alloc(
    formatter: Formatter,
    allocator: *const Allocator,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(bytes) = state(formatter).and_then(|s| s.format()) else {
            return Result::INVALID_VALUE;
        };
        fill_alloc(&bytes, allocator, out_ptr, out_len)
    }
}
