//! The parsers and encoders that need no terminal: SGR, OSC and paste.
//!
//! Ports `src/terminal/c/sgr.zig`, `osc.zig` and the free functions of `paste.zig` at `vt-1.1.0`.

use super::support::{self, fill, put, setting, slice};
use super::*;
use core::ffi::{c_char, c_void};
use qwertty_term_input::paste;
use qwertty_term_vt::osc;
use qwertty_term_vt::parser::{MAX_PARAMS, SepList};
use qwertty_term_vt::sgr::{Attribute, Parser};

// SGR

/// The value behind an `SgrParser` handle: the engine's parser, owning its input.
struct Sgr {
    params: Vec<u16>,
    state: Parser<'static>,
}

impl Sgr {
    fn next(&mut self) -> Option<SgrAttribute> {
        let mut parser = Parser {
            params: &self.params,
            ..self.state
        };
        let attribute = parser.next().map(attribute_c);
        self.state.idx = parser.idx;
        attribute
    }
}

/// # Safety
///
/// `parser` must be null or a live handle that nothing else is using.
unsafe fn sgr<'a>(parser: SgrParser) -> Option<&'a mut Sgr> {
    // SAFETY: Upheld by the caller.
    unsafe { parser.cast::<Sgr>().as_mut() }
}

/// The C form of an attribute. Slices point into the parser's input.
fn attribute_c(attribute: Attribute<'_>) -> SgrAttribute {
    use SgrAttributeTag as T;
    let mut value = SgrAttributeValue::default();
    let tag = match attribute {
        Attribute::Unset => T::UNSET,
        Attribute::Unknown(v) => {
            value.unknown = SgrUnknown {
                full_ptr: v.full.as_ptr(),
                full_len: v.full.len(),
                partial_ptr: v.partial.as_ptr(),
                partial_len: v.partial.len(),
            };
            T::UNKNOWN
        }
        Attribute::Bold => T::BOLD,
        Attribute::ResetBold => T::RESET_BOLD,
        Attribute::Italic => T::ITALIC,
        Attribute::ResetItalic => T::RESET_ITALIC,
        Attribute::Faint => T::FAINT,
        Attribute::Underline(v) => {
            value.underline = v as SgrUnderline::Type;
            T::UNDERLINE
        }
        Attribute::UnderlineColor(v) => {
            value.underline_color = v.into();
            T::UNDERLINE_COLOR
        }
        Attribute::UnderlineColor256(v) => {
            value.underline_color_256 = v;
            T::UNDERLINE_COLOR_256
        }
        Attribute::ResetUnderlineColor => T::RESET_UNDERLINE_COLOR,
        Attribute::Overline => T::OVERLINE,
        Attribute::ResetOverline => T::RESET_OVERLINE,
        Attribute::Blink => T::BLINK,
        Attribute::ResetBlink => T::RESET_BLINK,
        Attribute::Inverse => T::INVERSE,
        Attribute::ResetInverse => T::RESET_INVERSE,
        Attribute::Invisible => T::INVISIBLE,
        Attribute::ResetInvisible => T::RESET_INVISIBLE,
        Attribute::Strikethrough => T::STRIKETHROUGH,
        Attribute::ResetStrikethrough => T::RESET_STRIKETHROUGH,
        Attribute::DirectColorFg(v) => {
            value.direct_color_fg = v.into();
            T::DIRECT_COLOR_FG
        }
        Attribute::DirectColorBg(v) => {
            value.direct_color_bg = v.into();
            T::DIRECT_COLOR_BG
        }
        Attribute::Bg8(v) => {
            value.bg_8 = v as u8;
            T::BG_8
        }
        Attribute::Fg8(v) => {
            value.fg_8 = v as u8;
            T::FG_8
        }
        Attribute::ResetFg => T::RESET_FG,
        Attribute::ResetBg => T::RESET_BG,
        Attribute::Bg8Bright(v) => {
            value.bright_bg_8 = v as u8;
            T::BRIGHT_BG_8
        }
        Attribute::Fg8Bright(v) => {
            value.bright_fg_8 = v as u8;
            T::BRIGHT_FG_8
        }
        Attribute::Bg256(v) => {
            value.bg_256 = v;
            T::BG_256
        }
        Attribute::Fg256(v) => {
            value.fg_256 = v;
            T::FG_256
        }
    };
    SgrAttribute { tag, value }
}

pub unsafe extern "C" fn ghostty_sgr_new(
    _allocator: *const Allocator,
    parser: *mut SgrParser,
) -> Result::Type {
    let value = Sgr {
        params: Vec::new(),
        state: Parser::empty(),
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(parser, value) }
}

pub unsafe extern "C" fn ghostty_sgr_free(parser: SgrParser) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Sgr, _>(parser) }
}

pub unsafe extern "C" fn ghostty_sgr_reset(parser: SgrParser) {
    // SAFETY: Upheld by the caller.
    if let Some(s) = unsafe { sgr(parser) } {
        s.state.idx = 0;
    }
}

pub unsafe extern "C" fn ghostty_sgr_set_params(
    parser: SgrParser,
    params: *const u16,
    separators: *const c_char,
    len: usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(s), Some(params)) = (unsafe { (sgr(parser), slice(params, len)) }) else {
        return Result::INVALID_VALUE;
    };
    s.params = params.to_vec();
    s.state.params_sep = SepList::EMPTY;
    // SAFETY: Upheld by the caller.
    if let Some(separators) = unsafe { slice(separators.cast::<u8>(), len) } {
        if len > MAX_PARAMS {
            return Result::INVALID_VALUE;
        }
        for (i, _) in separators
            .iter()
            .enumerate()
            .filter(|(_, sep)| **sep == b':')
        {
            s.state.params_sep.set(i);
        }
    }
    s.state.idx = 0;
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_sgr_next(parser: SgrParser, attr: *mut SgrAttribute) -> bool {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(s), false) = (sgr(parser), attr.is_null()) else {
            return false;
        };
        let Some(next) = s.next() else {
            return false;
        };
        attr.write(next);
    }
    true
}

pub unsafe extern "C" fn ghostty_sgr_unknown_full(
    unknown: SgrUnknown,
    ptr: *mut *const u16,
) -> usize {
    if !ptr.is_null() {
        // SAFETY: Checked for null here; upheld by the caller.
        unsafe { ptr.write(unknown.full_ptr) };
    }
    unknown.full_len
}

pub unsafe extern "C" fn ghostty_sgr_unknown_partial(
    unknown: SgrUnknown,
    ptr: *mut *const u16,
) -> usize {
    if !ptr.is_null() {
        // SAFETY: Checked for null here; upheld by the caller.
        unsafe { ptr.write(unknown.partial_ptr) };
    }
    unknown.partial_len
}

pub unsafe extern "C" fn ghostty_sgr_attribute_tag(
    attr: *const SgrAttribute,
) -> SgrAttributeTag::Type {
    // SAFETY: Upheld by the caller.
    unsafe { attr.as_ref() }.map_or(SgrAttributeTag::UNSET, |a| a.tag)
}

pub unsafe extern "C" fn ghostty_sgr_attribute_value(
    attr: *mut SgrAttribute,
) -> *mut SgrAttributeValue {
    if attr.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Checked for null above; upheld by the caller.
    unsafe { &raw mut (*attr).value }
}

// OSC

/// The value behind an `OscParser` handle.
struct Osc {
    parser: osc::Parser,
    /// What the last `end` returned. The caller holds a pointer to it until it parses again.
    command: Option<osc::Command>,
}

/// # Safety
///
/// `parser` must be null or a live handle that nothing else is using.
unsafe fn osc_parser<'a>(parser: OscParser) -> Option<&'a mut Osc> {
    // SAFETY: Upheld by the caller.
    unsafe { parser.cast::<Osc>().as_mut() }
}

pub unsafe extern "C" fn ghostty_osc_new(
    _allocator: *const Allocator,
    parser: *mut OscParser,
) -> Result::Type {
    let value = Osc {
        parser: osc::Parser::with_allocator(),
        command: None,
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(parser, value) }
}

pub unsafe extern "C" fn ghostty_osc_free(parser: OscParser) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Osc, _>(parser) }
}

pub unsafe extern "C" fn ghostty_osc_reset(parser: OscParser) {
    // SAFETY: Upheld by the caller.
    if let Some(p) = unsafe { osc_parser(parser) } {
        p.command = None;
        p.parser.reset();
    }
}

pub unsafe extern "C" fn ghostty_osc_set(
    parser: OscParser,
    option: OscOption::Type,
    value: *const c_void,
) -> Result::Type {
    match option {
        OscOption::UNKNOWN_MAX_BYTES => {
            // SAFETY: Upheld by the caller. This option points to a `usize`.
            unsafe {
                let Some(p) = osc_parser(parser) else {
                    return Result::INVALID_VALUE;
                };
                p.parser.unknown_max_bytes = setting(value).unwrap_or(0);
            }
            Result::SUCCESS
        }
        OscOption::INVALID => Result::INVALID_VALUE,
        _ => Result::UNSUPPORTED,
    }
}

pub unsafe extern "C" fn ghostty_osc_next(parser: OscParser, byte: u8) {
    // SAFETY: Upheld by the caller.
    if let Some(p) = unsafe { osc_parser(parser) } {
        p.parser.next(byte);
    }
}

pub unsafe extern "C" fn ghostty_osc_end(parser: OscParser, terminator: u8) -> OscCommand {
    // SAFETY: Upheld by the caller.
    let Some(p) = (unsafe { osc_parser(parser) }) else {
        return core::ptr::null_mut();
    };
    p.command = p.parser.end(Some(terminator));
    p.command
        .as_mut()
        .map_or(core::ptr::null_mut(), |c| core::ptr::from_mut(c).cast())
}

pub unsafe extern "C" fn ghostty_osc_command_type(command: OscCommand) -> OscCommandType::Type {
    use OscCommandType as T;
    use osc::Command as C;
    // SAFETY: Upheld by the caller: the parser that made the command has not moved on.
    let Some(command) = (unsafe { command.cast::<C>().as_ref() }) else {
        return T::INVALID;
    };
    match command {
        C::ChangeWindowTitle(_) => T::CHANGE_WINDOW_TITLE,
        C::ChangeWindowIcon(_) => T::CHANGE_WINDOW_ICON,
        C::SemanticPrompt(_) => T::SEMANTIC_PROMPT,
        C::ClipboardContents { .. } => T::CLIPBOARD_CONTENTS,
        C::ReportPwd { .. } => T::REPORT_PWD,
        C::MouseShape { .. } => T::MOUSE_SHAPE,
        C::ColorOperation { .. } => T::COLOR_OPERATION,
        C::KittyColorProtocol(_) => T::KITTY_COLOR_PROTOCOL,
        C::ShowDesktopNotification { .. } => T::SHOW_DESKTOP_NOTIFICATION,
        C::HyperlinkStart { .. } => T::HYPERLINK_START,
        C::HyperlinkEnd => T::HYPERLINK_END,
        C::ConemuSleep { .. } => T::CONEMU_SLEEP,
        C::ConemuShowMessageBox(_) => T::CONEMU_SHOW_MESSAGE_BOX,
        C::ConemuChangeTabTitle(_) => T::CONEMU_CHANGE_TAB_TITLE,
        C::ConemuProgressReport(_) => T::CONEMU_PROGRESS_REPORT,
        C::ConemuWaitInput => T::CONEMU_WAIT_INPUT,
        C::ConemuGuimacro(_) => T::CONEMU_GUIMACRO,
        C::ConemuRunProcess(_) => T::CONEMU_RUN_PROCESS,
        C::ConemuOutputEnvironmentVariable(_) => T::CONEMU_OUTPUT_ENVIRONMENT_VARIABLE,
        C::ConemuXtermEmulation { .. } => T::CONEMU_XTERM_EMULATION,
        C::ConemuComment(_) => T::CONEMU_COMMENT,
        C::KittyTextSizing(_) => T::KITTY_TEXT_SIZING,
        C::KittyClipboardProtocol(_) => T::KITTY_CLIPBOARD_PROTOCOL,
        C::KittyDndProtocol(_) => T::KITTY_DND_PROTOCOL,
        C::HierarchicalContext(_) => T::HIERARCHICAL_CONTEXT,
        C::KittyDesktopNotification(_) => T::KITTY_DESKTOP_NOTIFICATION,
        C::Unknown(_) => T::UNKNOWN,
        C::ProgramStatus(_) => T::PROGRAM_STATUS,
    }
}

pub unsafe extern "C" fn ghostty_osc_command_data(
    command: OscCommand,
    data: OscCommandData::Type,
    out: *mut c_void,
) -> Result::Type {
    use OscCommandData as D;
    match data {
        D::CHANGE_WINDOW_TITLE_STR
        | D::UNKNOWN_CONTENT
        | D::UNKNOWN_TRUNCATED
        | D::UNKNOWN_TERMINATOR => {}
        D::INVALID => return Result::INVALID_VALUE,
        _ => return Result::UNSUPPORTED,
    }
    // SAFETY: Upheld by the caller: the parser that made the command has not moved on, and `out`
    // points to the type the key documents.
    unsafe {
        let (Some(command), false) = (command.cast::<osc::Command>().as_ref(), out.is_null())
        else {
            return Result::INVALID_VALUE;
        };
        match (data, command) {
            (D::CHANGE_WINDOW_TITLE_STR, osc::Command::ChangeWindowTitle(title)) => {
                put(out, String::from(title.as_slice()))
            }
            (D::UNKNOWN_CONTENT, osc::Command::Unknown(v)) => {
                put(out, String::from(v.content.as_slice()))
            }
            (D::UNKNOWN_TRUNCATED, osc::Command::Unknown(v)) => put(out, v.truncated),
            (D::UNKNOWN_TERMINATOR, osc::Command::Unknown(v)) => put(
                out,
                match v.terminator {
                    osc::Terminator::St => OscTerminator::ST,
                    osc::Terminator::Bel => OscTerminator::BEL,
                },
            ),
            _ => Result::NO_VALUE,
        }
    }
}

// Paste

pub unsafe extern "C" fn ghostty_paste_is_safe(data: *const c_char, len: usize) -> bool {
    // SAFETY: Upheld by the caller.
    paste::is_safe(unsafe { slice(data.cast(), len) }.unwrap_or(&[]))
}

pub unsafe extern "C" fn ghostty_paste_encode(
    data: *mut c_char,
    data_len: usize,
    bracketed: bool,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    let mut bytes = Vec::new();
    // SAFETY: Upheld by the caller.
    let input = unsafe { slice(data.cast_const().cast::<u8>(), data_len) }.unwrap_or(&[]);
    paste::encode_writer(&mut bytes, input, paste::Options { bracketed })
        .expect("writing to memory succeeds");
    // SAFETY: Upheld by the caller.
    unsafe { fill(&bytes, buf, buf_len, out_written) }
}
