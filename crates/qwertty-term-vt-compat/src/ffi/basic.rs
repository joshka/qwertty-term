//! Functions that need no terminal: colors, reports, cells, rows, styles, Unicode and build info.
//!
//! Ports `src/terminal/c/{allocator,build_info,color,color_scheme,focus,cell,row,style,
//! size_report,modes,unicode}.zig` at `vt-1.1.0`.

use super::support::{fill, get_multi, palette_c, put, slice};
use super::*;
use core::ffi::{c_char, c_void};
use qwertty_term_vt::color::{self, PaletteMask, Rgb, x11_color};
use qwertty_term_vt::page::style::{Color, DEFAULT_ID, Style as EngineStyle, Underline};
use qwertty_term_vt::page::{Cell as EngineCell, Row as EngineRow};
use qwertty_term_vt::{modes, unicode};
use std::sync::OnceLock;

// Memory

fn byte_layout(len: usize) -> Option<std::alloc::Layout> {
    std::alloc::Layout::array::<u8>(len).ok()
}

pub unsafe extern "C" fn ghostty_alloc(allocator: *const Allocator, len: usize) -> *mut u8 {
    if len == 0 {
        return core::ptr::null_mut();
    }
    if allocator.is_null() {
        return match byte_layout(len) {
            // SAFETY: The layout is not zero-sized.
            Some(layout) => unsafe { std::alloc::alloc(layout) },
            None => core::ptr::null_mut(),
        };
    }
    // SAFETY: The caller passes a valid allocator with a valid vtable.
    unsafe {
        match (*(*allocator).vtable).alloc {
            Some(alloc) => alloc((*allocator).ctx, len, 0, 0).cast(),
            None => core::ptr::null_mut(),
        }
    }
}

pub unsafe extern "C" fn ghostty_free(allocator: *const Allocator, ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if allocator.is_null() {
        if let Some(layout) = byte_layout(len) {
            // SAFETY: The caller got `ptr` from `ghostty_alloc` with this length.
            unsafe { std::alloc::dealloc(ptr, layout) };
        }
        return;
    }
    // SAFETY: The caller passes the allocator that made `ptr`.
    unsafe {
        if let Some(free) = (*(*allocator).vtable).free {
            free((*allocator).ctx, ptr.cast(), len, 0, 0);
        }
    }
}

pub unsafe extern "C" fn ghostty_sized_init(ptr: *mut c_void, size: usize) {
    if ptr.is_null() || size < size_of::<usize>() {
        return;
    }
    // SAFETY: The caller promises `size` writable bytes starting with a `usize`.
    unsafe {
        core::ptr::write_bytes(ptr.cast::<u8>(), 0, size);
        ptr.cast::<usize>().write(size);
    }
}

// Build info

pub unsafe extern "C" fn ghostty_version() -> *const c_char {
    VT_VERSION.as_ptr()
}

pub unsafe extern "C" fn ghostty_build_info(
    data: BuildInfo::Type,
    out: *mut c_void,
) -> Result::Type {
    // SAFETY: The caller passes an out-pointer of the type `data` documents.
    unsafe {
        match data {
            BuildInfo::INVALID => Result::INVALID_VALUE,
            // The engine has vector code for 64-bit ARM only.
            BuildInfo::SIMD => put(out, cfg!(target_arch = "aarch64")),
            BuildInfo::TMUX_CONTROL_MODE => put(out, false),
            BuildInfo::KITTY_GRAPHICS => put(out, true),
            BuildInfo::OPTIMIZE => put(
                out,
                if cfg!(debug_assertions) {
                    OptimizeMode::DEBUG
                } else {
                    OptimizeMode::RELEASE_FAST
                },
            ),
            BuildInfo::VERSION_STRING => put(out, String::from(VT_VERSION.to_bytes())),
            BuildInfo::VERSION_MAJOR => put(out, VT_VERSION_MAJOR as usize),
            BuildInfo::VERSION_MINOR => put(out, VT_VERSION_MINOR as usize),
            BuildInfo::VERSION_PATCH => put(out, VT_VERSION_PATCH as usize),
            BuildInfo::VERSION_PRE | BuildInfo::VERSION_BUILD => put(out, String::from(&b""[..])),
            BuildInfo::FEATURE_SNAPSHOT
            | BuildInfo::FEATURE_FORMATTER
            | BuildInfo::FEATURE_SELECTION
            | BuildInfo::FEATURE_SEARCH
            | BuildInfo::FEATURE_RENDER_STATE
            | BuildInfo::FEATURE_INPUT_ENCODE
            | BuildInfo::FEATURE_COLOR
            | BuildInfo::FEATURE_GRID_INTROSPECTION
            | BuildInfo::FEATURE_GLYPH_PROTOCOL => put(out, true),
            _ => Result::UNSUPPORTED,
        }
    }
}

// Colors

pub unsafe extern "C" fn ghostty_color_rgb_get(
    color: *const ColorRgb,
    r: *mut u8,
    g: *mut u8,
    b: *mut u8,
) {
    // SAFETY: The caller passes pointers that are null or valid.
    unsafe {
        let Some(c) = color.as_ref() else { return };
        for (out, value) in [(r, c.r), (g, c.g), (b, c.b)] {
            if !out.is_null() {
                out.write(value);
            }
        }
    }
}

/// Parse a C string slice with `parse` and store the result.
unsafe fn parse_text<T>(
    ptr: *const c_char,
    len: usize,
    out: *mut T,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result::Type {
    if out.is_null() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: The caller passes a pointer that is null or valid for `len` bytes.
    let text = unsafe { slice(ptr.cast::<u8>(), len) };
    // Every accepted spelling is ASCII, so text that isn't UTF-8 can't be valid.
    match text
        .and_then(|t| core::str::from_utf8(t).ok())
        .and_then(parse)
    {
        Some(value) => {
            // SAFETY: Checked for null above.
            unsafe { out.write(value) };
            Result::SUCCESS
        }
        None => Result::INVALID_VALUE,
    }
}

pub unsafe extern "C" fn ghostty_color_parse_x11(
    name: *const c_char,
    len: usize,
    out: *mut ColorRgb,
) -> Result::Type {
    // SAFETY: Forwarded from the caller.
    unsafe {
        parse_text(name, len, out, |s| {
            x11_color::get(s.trim_matches([' ', '\t'])).map(Into::into)
        })
    }
}

pub unsafe extern "C" fn ghostty_color_parse(
    value: *const c_char,
    len: usize,
    out: *mut ColorRgb,
) -> Result::Type {
    // SAFETY: Forwarded from the caller.
    unsafe { parse_text(value, len, out, |s| Rgb::parse(s).ok().map(Into::into)) }
}

pub unsafe extern "C" fn ghostty_color_parse_palette_entry(
    value: *const c_char,
    len: usize,
    out_index: *mut u8,
    out_rgb: *mut ColorRgb,
) -> Result::Type {
    if out_index.is_null() || out_rgb.is_null() {
        return Result::INVALID_VALUE;
    }
    let mut entry = (0u8, ColorRgb::default());
    // SAFETY: Forwarded from the caller.
    let result = unsafe {
        parse_text(value, len, &raw mut entry, |s| {
            let e = color::parse_palette_entry(s).ok()?;
            Some((e.index, e.color.into()))
        })
    };
    if result == Result::SUCCESS {
        // SAFETY: Checked for null above.
        unsafe {
            out_index.write(entry.0);
            out_rgb.write(entry.1);
        }
    }
    result
}

pub unsafe extern "C" fn ghostty_color_palette_default(out: *mut ColorRgb) {
    if !out.is_null() {
        // SAFETY: The caller passes room for 256 colors.
        unsafe {
            out.cast::<[ColorRgb; 256]>()
                .write(palette_c(&color::DEFAULT))
        };
    }
}

pub unsafe extern "C" fn ghostty_color_palette_generate(
    base: *const ColorRgb,
    skip: *const ColorPaletteMask,
    bg: *const ColorRgb,
    fg: *const ColorRgb,
    harmonious: bool,
    out: *mut ColorRgb,
) {
    // SAFETY: The caller passes pointers that are null or valid, with 256 colors in palettes.
    unsafe {
        let (Some(bg), Some(fg)) = (bg.as_ref(), fg.as_ref()) else {
            return;
        };
        if out.is_null() {
            return;
        }
        let base = match base.cast::<[ColorRgb; 256]>().as_ref() {
            Some(base) => base.map(Into::into),
            None => color::DEFAULT,
        };
        let mut mask = PaletteMask::EMPTY;
        if let Some(skip) = skip.as_ref() {
            for i in (0..256).filter(|i| skip.bits[i >> 6] >> (i & 63) & 1 != 0) {
                mask.set(i);
            }
        }
        let result = color::generate_256_color(base, mask, (*bg).into(), (*fg).into(), harmonious);
        out.cast::<[ColorRgb; 256]>().write(palette_c(&result));
    }
}

unsafe fn rgb(c: *const ColorRgb) -> Option<Rgb> {
    // SAFETY: The caller passes a pointer that is null or valid.
    unsafe { c.as_ref() }.map(|c| (*c).into())
}

pub unsafe extern "C" fn ghostty_color_luminance(color: *const ColorRgb) -> f64 {
    // SAFETY: Forwarded from the caller.
    unsafe { rgb(color) }.map_or(0.0, Rgb::luminance)
}

pub unsafe extern "C" fn ghostty_color_perceived_luminance(color: *const ColorRgb) -> f64 {
    // SAFETY: Forwarded from the caller.
    unsafe { rgb(color) }.map_or(0.0, Rgb::perceived_luminance)
}

pub unsafe extern "C" fn ghostty_color_contrast(a: *const ColorRgb, b: *const ColorRgb) -> f64 {
    // SAFETY: Forwarded from the caller.
    match unsafe { (rgb(a), rgb(b)) } {
        (Some(a), Some(b)) => a.contrast(b),
        _ => 0.0,
    }
}

struct X11Table(Vec<ColorX11Entry>);
// SAFETY: The table is never changed, and its names are leaked, so they live forever.
unsafe impl Send for X11Table {}
// SAFETY: As above.
unsafe impl Sync for X11Table {}

pub unsafe extern "C" fn ghostty_color_x11_names() -> *const ColorX11Entry {
    static TABLE: OnceLock<X11Table> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let mut names = Vec::new();
            let mut offsets = Vec::new();
            for entry in x11_color::entries() {
                offsets.push(names.len());
                names.extend_from_slice(entry.name.as_bytes());
                names.push(0);
            }
            let names: &'static [u8] = names.leak();
            let mut table: Vec<ColorX11Entry> = x11_color::entries()
                .iter()
                .zip(offsets)
                .map(|(entry, start)| ColorX11Entry {
                    name: names[start..].as_ptr().cast(),
                    color: entry.color.into(),
                })
                .collect();
            // The list ends with a null name.
            table.push(ColorX11Entry::default());
            X11Table(table)
        })
        .0
        .as_ptr()
}

pub unsafe extern "C" fn ghostty_color_x11_name_count() -> usize {
    x11_color::entries().len()
}

// Reports

pub unsafe extern "C" fn ghostty_color_scheme_report_encode(
    scheme: ColorScheme::Type,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    let report: &[u8] = match scheme {
        ColorScheme::DARK => b"\x1b[?997;1n",
        ColorScheme::LIGHT => b"\x1b[?997;2n",
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Forwarded from the caller.
    unsafe { fill(report, buf, buf_len, out_written) }
}

pub unsafe extern "C" fn ghostty_focus_encode(
    event: FocusEvent::Type,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    let report: &[u8] = match event {
        FocusEvent::GAINED => b"\x1b[I",
        FocusEvent::LOST => b"\x1b[O",
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Forwarded from the caller.
    unsafe { fill(report, buf, buf_len, out_written) }
}

pub unsafe extern "C" fn ghostty_mode_report_encode(
    mode: Mode,
    state: ModeReportState::Type,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    let report = modes::Report {
        tag: mode_tag(mode),
        state: match state {
            ModeReportState::NOT_RECOGNIZED => modes::ReportState::NotRecognized,
            ModeReportState::SET => modes::ReportState::Set,
            ModeReportState::RESET => modes::ReportState::Reset,
            ModeReportState::PERMANENTLY_SET => modes::ReportState::PermanentlySet,
            ModeReportState::PERMANENTLY_RESET => modes::ReportState::PermanentlyReset,
            _ => return Result::INVALID_VALUE,
        },
    };
    let mut text = std::string::String::new();
    report.encode(&mut text);
    // SAFETY: Forwarded from the caller.
    unsafe { fill(text.as_bytes(), buf, buf_len, out_written) }
}

/// Unpack a C mode: the number in the low 15 bits and the ANSI flag in the top one.
pub(super) fn mode_tag(mode: Mode) -> modes::ModeTag {
    modes::ModeTag {
        value: mode & 0x7fff,
        ansi: mode & 0x8000 != 0,
    }
}

pub unsafe extern "C" fn ghostty_size_report_encode(
    style: SizeReportStyle::Type,
    size: *const SizeReportSize,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: The caller passes a pointer that is null or valid.
    let Some(s) = (unsafe { size.as_ref() }) else {
        return Result::INVALID_VALUE;
    };
    let width = u64::from(s.columns) * u64::from(s.cell_width);
    let height = u64::from(s.rows) * u64::from(s.cell_height);
    let text = match style {
        SizeReportStyle::MODE_2048 => {
            format!("\x1b[48;{};{};{height};{width}t", s.rows, s.columns)
        }
        SizeReportStyle::CSI_14_T => format!("\x1b[4;{height};{width}t"),
        SizeReportStyle::CSI_16_T => format!("\x1b[6;{};{}t", s.cell_height, s.cell_width),
        SizeReportStyle::CSI_18_T => format!("\x1b[8;{};{}t", s.rows, s.columns),
        SizeReportStyle::CSI_19_T => format!("\x1b[9;{};{}t", s.rows, s.columns),
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Forwarded from the caller.
    unsafe { fill(text.as_bytes(), buf, buf_len, out_written) }
}

// Cells and rows

pub unsafe extern "C" fn ghostty_cell_get(
    cell: Cell,
    data: CellData::Type,
    out: *mut c_void,
) -> Result::Type {
    // SAFETY: The engine's cell is a transparent `u64` and every bit pattern is a valid one.
    let cell = unsafe { core::mem::transmute::<u64, EngineCell>(cell) };
    // SAFETY: The caller passes an out-pointer of the type `data` documents.
    unsafe {
        match data {
            CellData::INVALID => Result::INVALID_VALUE,
            CellData::CODEPOINT => put(out, cell.codepoint()),
            CellData::CONTENT_TAG => put(out, cell.content_tag() as CellContentTag::Type),
            CellData::WIDE => put(out, cell.wide() as CellWide::Type),
            CellData::HAS_TEXT => put(out, cell.has_text()),
            CellData::HAS_STYLING => put(out, cell.style_id() != DEFAULT_ID),
            CellData::STYLE_ID => put(out, cell.style_id()),
            CellData::HAS_HYPERLINK => put(out, cell.hyperlink()),
            CellData::PROTECTED => put(out, cell.protected()),
            CellData::SEMANTIC_CONTENT => {
                put(out, cell.semantic_content() as CellSemanticContent::Type)
            }
            CellData::COLOR_PALETTE => put(out, cell.color_palette()),
            CellData::COLOR_RGB => {
                let (r, g, b) = cell.color_rgb();
                put(out, ColorRgb { r, g, b })
            }
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_cell_get_multi(
    cell: Cell,
    count: usize,
    keys: *const CellData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Forwarded from the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_cell_get(cell, key, out)
        })
    }
}

pub unsafe extern "C" fn ghostty_row_get(
    row: Row,
    data: RowData::Type,
    out: *mut c_void,
) -> Result::Type {
    // SAFETY: The engine's row is a transparent `u64` and every bit pattern is a valid one.
    let row = unsafe { core::mem::transmute::<u64, EngineRow>(row) };
    // SAFETY: The caller passes an out-pointer of the type `data` documents.
    unsafe {
        match data {
            RowData::INVALID => Result::INVALID_VALUE,
            RowData::WRAP => put(out, row.wrap()),
            RowData::WRAP_CONTINUATION => put(out, row.wrap_continuation()),
            RowData::GRAPHEME => put(out, row.grapheme()),
            RowData::STYLED => put(out, row.styled()),
            RowData::HYPERLINK => put(out, row.hyperlink()),
            RowData::SEMANTIC_PROMPT => put(out, row.semantic_prompt() as RowSemanticPrompt::Type),
            RowData::KITTY_VIRTUAL_PLACEHOLDER => put(out, row.kitty_virtual_placeholder()),
            RowData::DIRTY => put(out, row.dirty()),
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_row_get_multi(
    row: Row,
    count: usize,
    keys: *const RowData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Forwarded from the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_row_get(row, key, out)
        })
    }
}

// Styles

/// Convert an engine style to the C layout, with unused bytes zero.
pub(super) fn style_c(style: &EngineStyle) -> Style {
    fn color(c: Color) -> StyleColor {
        let mut out = StyleColor::default();
        match c {
            Color::None => {}
            Color::Palette(index) => {
                out.tag = StyleColorTag::PALETTE as u8;
                out.value.palette = index;
            }
            Color::Rgb(rgb) => {
                out.tag = StyleColorTag::RGB as u8;
                out.value.rgb = rgb.into();
            }
        }
        out
    }
    let f = style.flags;
    let underline = match f.underline {
        Underline::None => SgrUnderline::NONE,
        Underline::Single => SgrUnderline::SINGLE,
        Underline::Double => SgrUnderline::DOUBLE,
        Underline::Curly => SgrUnderline::CURLY,
        Underline::Dotted => SgrUnderline::DOTTED,
        Underline::Dashed => SgrUnderline::DASHED,
    };
    let flags = [
        (f.bold, STYLE_FLAG_BOLD),
        (f.italic, STYLE_FLAG_ITALIC),
        (f.faint, STYLE_FLAG_FAINT),
        (f.blink, STYLE_FLAG_BLINK),
        (f.inverse, STYLE_FLAG_INVERSE),
        (f.invisible, STYLE_FLAG_INVISIBLE),
        (f.strikethrough, STYLE_FLAG_STRIKETHROUGH),
        (f.overline, STYLE_FLAG_OVERLINE),
    ]
    .into_iter()
    .fold(
        (underline as u16) << STYLE_UNDERLINE_SHIFT,
        |bits, (on, flag)| if on { bits | flag } else { bits },
    );
    Style {
        fg_color: color(style.fg_color),
        bg_color: color(style.bg_color),
        underline_color: color(style.underline_color),
        flags,
        reserved: 0,
    }
}

pub unsafe extern "C" fn ghostty_style_default(style: *mut Style) {
    if !style.is_null() {
        // SAFETY: Checked for null here; the caller promises it is writable.
        unsafe { style.write(Style::default()) };
    }
}

pub unsafe extern "C" fn ghostty_style_is_default(style: *const Style) -> bool {
    // SAFETY: The caller passes a pointer that is null or valid.
    let Some(style) = (unsafe { style.as_ref() }) else {
        return false;
    };
    const FLAGS: u16 = 0xff | STYLE_UNDERLINE_MASK;
    let no_color = |c: &StyleColor| {
        // SAFETY: Every field of the union is plain bytes and `rgb` covers all of them.
        let rgb = unsafe { c.value.rgb };
        (c.tag, rgb.r, rgb.g, rgb.b) == (0, 0, 0, 0)
    };
    no_color(&style.fg_color)
        && no_color(&style.bg_color)
        && no_color(&style.underline_color)
        && style.flags & FLAGS == 0
}

// Unicode

pub unsafe extern "C" fn ghostty_unicode_codepoint_width(cp: u32) -> u8 {
    if cp > 0x10_ffff {
        return 1;
    }
    unicode::codepoint_width(cp)
}

pub unsafe extern "C" fn ghostty_unicode_grapheme_width(
    cps: *const u32,
    len: usize,
    width: *mut u8,
) -> usize {
    // SAFETY: The caller passes a pointer that is null or valid for `len` codepoints.
    let (count, columns) = match unsafe { slice(cps, len) } {
        Some(cps) if !cps.is_empty() => {
            let result = unicode::grapheme_width(cps);
            (result.len, result.width)
        }
        _ => (0, 0),
    };
    if !width.is_null() {
        // SAFETY: Checked for null here; the caller promises it is writable.
        unsafe { width.write(columns) };
    }
    count
}
