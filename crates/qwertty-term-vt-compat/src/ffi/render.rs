//! The render state and its row, cell and image iterators.
//!
//! Ports `src/terminal/c/render.zig` at `vt-1.1.0`.
//!
//! The iterators point into the render state. As in the C library, updating or freeing the state
//! ends their use, apart from filling them again.

use super::support::{get_multi, palette_c, put, setting, sized_ok};
use super::terminal::terminal_ref;
use super::*;
use core::ffi::c_void;
use qwertty_term_vt::color::{Palette, Rgb};
use qwertty_term_vt::page::style::Color;
use qwertty_term_vt::page::{Cell as EngineCell, ContentTag};
use qwertty_term_vt::render::{
    Dirty, ImageLayer as EngineLayer, ImagePlacement, ImageProtocol as EngineProtocol,
    KittyPlacementKind, Overscan, RenderState as EngineState, Row as EngineRow,
};
use qwertty_term_vt::screen::cursor::CursorStyle as EngineCursorStyle;

struct State {
    state: EngineState,
    /// Takes effect at the next update.
    overscan: Overscan,
}

/// Before the first call to `next`, so that adding one gives the first index.
const BEFORE: usize = usize::MAX;

/// The rows the last update captured, and the current one.
struct Rows {
    state: *mut EngineState,
    /// The index in `row_data` of the first row.
    start: usize,
    len: usize,
    y: usize,
}

/// The cells of one row, and the current one.
struct Cells {
    row: *const EngineRow,
    palette: *const Palette,
    len: usize,
    x: usize,
}

struct Images {
    placements: *const ImagePlacement,
    len: usize,
    next: usize,
    current: Option<ImagePlacement>,
}

/// # Safety
///
/// `state` must be null or a live handle, with no other reference to it in use.
unsafe fn state_mut<'a>(state: RenderState) -> Option<&'a mut State> {
    // SAFETY: Upheld by the caller.
    unsafe { state.cast::<State>().as_mut() }
}

fn dirty_c(dirty: Dirty) -> RenderStateDirty::Type {
    match dirty {
        Dirty::False => RenderStateDirty::FALSE,
        Dirty::Partial => RenderStateDirty::PARTIAL,
        Dirty::Full => RenderStateDirty::FULL,
    }
}

fn cursor_style_c(style: EngineCursorStyle) -> CursorStyle::Type {
    match style {
        EngineCursorStyle::Bar => CursorStyle::BAR,
        EngineCursorStyle::Block => CursorStyle::BLOCK,
        EngineCursorStyle::Underline => CursorStyle::UNDERLINE,
        EngineCursorStyle::BlockHollow => CursorStyle::BLOCK_HOLLOW,
    }
}

fn overscan_c(overscan: Overscan) -> RenderStateOverscan {
    RenderStateOverscan {
        above: overscan.above,
        below: overscan.below,
    }
}

pub unsafe extern "C" fn ghostty_render_state_new(
    _allocator: *const Allocator,
    state: *mut RenderState,
) -> Result::Type {
    let new = State {
        state: EngineState::new(),
        overscan: Overscan::default(),
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(state, new) }
}

pub unsafe extern "C" fn ghostty_render_state_free(state: RenderState) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<State, _>(state) };
}

pub unsafe extern "C" fn ghostty_render_state_update(
    state: RenderState,
    terminal: Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        match ghostty_render_state_begin_update(state, terminal) {
            Result::SUCCESS => ghostty_render_state_end_update(state),
            error => error,
        }
    }
}

pub unsafe extern "C" fn ghostty_render_state_begin_update(
    state: RenderState,
    terminal: Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (Some(s), Some(t)) = (unsafe { (state_mut(state), terminal_ref(terminal)) }) else {
        return Result::INVALID_VALUE;
    };
    s.state.overscan_request = s.overscan;
    s.state.begin_update(t);
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_render_state_end_update(state: RenderState) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(s) = (unsafe { state_mut(state) }) else {
        return Result::INVALID_VALUE;
    };
    s.state.end_update();
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_render_state_clean(state: RenderState) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let Some(s) = (unsafe { state_mut(state) }) else {
        return Result::INVALID_VALUE;
    };
    s.state.clean();
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_render_state_get(
    state: RenderState,
    data: RenderStateData::Type,
    out: *mut c_void,
) -> Result::Type {
    use RenderStateData as D;
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has.
    unsafe {
        let Some(wrapper) = state_mut(state).filter(|_| !out.is_null()) else {
            return Result::INVALID_VALUE;
        };
        let request = wrapper.overscan;
        let s = &mut wrapper.state;
        let viewport = s.cursor.viewport;
        match data {
            D::INVALID => Result::INVALID_VALUE,
            D::COLS => put(out, s.cols),
            D::ROWS => put(out, s.rows),
            D::DIRTY => put(out, dirty_c(s.dirty)),
            D::ROW_ITERATOR => {
                let handle = *out.cast::<RenderStateRowIterator>();
                let Some(it) = handle.cast::<Rows>().as_mut() else {
                    return Result::INVALID_VALUE;
                };
                let range = s.row_data_range();
                *it = Rows {
                    // From the handle rather than from `s`: later calls borrow the state again,
                    // which would end the validity of a pointer made from this borrow.
                    state: &raw mut (*state.cast::<State>()).state,
                    start: range.start,
                    len: range.len(),
                    y: BEFORE,
                };
                Result::SUCCESS
            }
            D::COLOR_BACKGROUND => put(out, ColorRgb::from(s.colors.background)),
            D::COLOR_FOREGROUND => put(out, ColorRgb::from(s.colors.foreground)),
            D::COLOR_CURSOR => maybe(out, s.colors.cursor.map(ColorRgb::from)),
            D::COLOR_CURSOR_HAS_VALUE => put(out, s.colors.cursor.is_some()),
            D::COLOR_PALETTE => put(out, palette_c(&s.colors.palette)),
            D::CURSOR_VISUAL_STYLE => put(out, cursor_style_c(s.cursor.visual_style)),
            D::CURSOR_VISIBLE => put(out, s.cursor.visible),
            D::CURSOR_BLINKING => put(out, s.cursor.blinking),
            D::CURSOR_PASSWORD_INPUT => put(out, s.cursor.password_input),
            D::CURSOR_VIEWPORT_HAS_VALUE => put(out, viewport.is_some()),
            D::CURSOR_VIEWPORT_X => maybe(out, viewport.map(|v| v.x)),
            D::CURSOR_VIEWPORT_Y => maybe(out, viewport.map(|v| v.y)),
            D::CURSOR_VIEWPORT_WIDE_TAIL => maybe(out, viewport.map(|v| v.wide_tail)),
            D::CURSOR => {
                let out = &mut *out.cast::<RenderStateCursor>();
                if !sized_ok::<RenderStateCursor>(out.size) {
                    return Result::INVALID_VALUE;
                }
                out.viewport_has_value = viewport.is_some();
                if let Some(v) = viewport {
                    out.viewport_x = v.x;
                    out.viewport_y = v.y;
                    out.wide_tail = v.wide_tail;
                }
                out.visible = s.cursor.visible;
                out.blinking = s.cursor.blinking;
                out.password_input = s.cursor.password_input;
                out.visual_style = cursor_style_c(s.cursor.visual_style);
                Result::SUCCESS
            }
            D::COLORS => {
                let out = &mut *out.cast::<RenderStateColors>();
                if !sized_ok::<RenderStateColors>(out.size) {
                    return Result::INVALID_VALUE;
                }
                out.background = s.colors.background.into();
                out.foreground = s.colors.foreground.into();
                if let Some(cursor) = s.colors.cursor {
                    out.cursor = cursor.into();
                }
                out.cursor_has_value = s.colors.cursor.is_some();
                out.palette = palette_c(&s.colors.palette);
                Result::SUCCESS
            }
            D::OVERSCAN => put(out, overscan_c(s.overscan)),
            D::OVERSCAN_REQUEST => put(out, overscan_c(request)),
            D::IMAGE_ITERATOR => {
                let handle = *out.cast::<RenderStateImageIterator>();
                let Some(it) = handle.cast::<Images>().as_mut() else {
                    return Result::INVALID_VALUE;
                };
                let placements = s.image_placement_iterator().as_slice();
                *it = Images {
                    placements: placements.as_ptr(),
                    len: placements.len(),
                    next: 0,
                    current: None,
                };
                Result::SUCCESS
            }
            D::IMAGE_PLACEMENTS_GENERATION => put(out, s.image_placements_generation()),
            _ => Result::UNSUPPORTED,
        }
    }
}

/// Write an optional value, or report that there is none.
///
/// # Safety
///
/// As [`put`].
unsafe fn maybe<T>(out: *mut c_void, value: Option<T>) -> Result::Type {
    match value {
        // SAFETY: Upheld by the caller.
        Some(value) => unsafe { put(out, value) },
        None => Result::NO_VALUE,
    }
}

pub unsafe extern "C" fn ghostty_render_state_get_multi(
    state: RenderState,
    count: usize,
    keys: *const RenderStateData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_render_state_get(state, key, out)
        })
    }
}

pub unsafe extern "C" fn ghostty_render_state_set(
    state: RenderState,
    option: RenderStateOption::Type,
    value: *const c_void,
) -> Result::Type {
    use RenderStateOption as O;
    // SAFETY: Upheld by the caller. Each option documents the type its value points to.
    unsafe {
        match (option, state_mut(state)) {
            (O::DIRTY, Some(s)) => {
                s.state.dirty = match setting(value) {
                    Some(RenderStateDirty::FALSE) => Dirty::False,
                    Some(RenderStateDirty::PARTIAL) => Dirty::Partial,
                    Some(RenderStateDirty::FULL) => Dirty::Full,
                    _ => return Result::INVALID_VALUE,
                }
            }
            (O::OVERSCAN, Some(s)) => {
                let request = setting::<RenderStateOverscan>(value).unwrap_or_default();
                s.overscan = Overscan {
                    above: request.above,
                    below: request.below,
                };
            }
            (O::INVALID | O::DIRTY | O::OVERSCAN, _) => return Result::INVALID_VALUE,
            _ => return Result::UNSUPPORTED,
        }
    }
    Result::SUCCESS
}

// Rows

impl Rows {
    /// The current row.
    ///
    /// # Safety
    ///
    /// The state must not have been updated or freed since the iterator was filled, and no other
    /// reference to the row may be in use.
    unsafe fn current<'a>(&self) -> Option<&'a mut EngineRow> {
        if self.y >= self.len {
            return None;
        }
        // SAFETY: `len` is zero until the iterator is filled. The rest is upheld by the caller.
        unsafe { (&mut (*self.state).row_data).get_mut(self.start + self.y) }
    }
}

pub unsafe extern "C" fn ghostty_render_state_row_iterator_new(
    _allocator: *const Allocator,
    out_iterator: *mut RenderStateRowIterator,
) -> Result::Type {
    let rows = Rows {
        state: core::ptr::null_mut(),
        start: 0,
        len: 0,
        y: BEFORE,
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(out_iterator, rows) }
}

pub unsafe extern "C" fn ghostty_render_state_row_iterator_free(iterator: RenderStateRowIterator) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Rows, _>(iterator) };
}

pub unsafe extern "C" fn ghostty_render_state_row_iterator_next(
    iterator: RenderStateRowIterator,
) -> bool {
    // SAFETY: Upheld by the caller.
    let Some(it) = (unsafe { iterator.cast::<Rows>().as_mut() }) else {
        return false;
    };
    let next = it.y.wrapping_add(1);
    if next >= it.len {
        return false;
    }
    it.y = next;
    true
}

pub unsafe extern "C" fn ghostty_render_state_row_iterator_next_dirty(
    iterator: RenderStateRowIterator,
    out_y: *mut u16,
) -> bool {
    // SAFETY: Upheld by the caller. A filled iterator has a live state.
    unsafe {
        let (Some(it), Some(out)) = (iterator.cast::<Rows>().as_mut(), out_y.as_mut()) else {
            return false;
        };
        let Some(state) = it.state.as_ref() else {
            return false;
        };
        let mut rest = it.y.wrapping_add(1)..it.len;
        let next = match state.dirty {
            Dirty::False => None,
            Dirty::Full => rest.next(),
            Dirty::Partial => rest.find(|y| state.row_data[it.start + y].dirty),
        };
        let Some(next) = next else {
            return false;
        };
        it.y = next;
        // At most a viewport and two overscans, which C also reports as 16 bits.
        *out = next as u16;
    }
    true
}

pub unsafe extern "C" fn ghostty_render_state_row_get(
    iterator: RenderStateRowIterator,
    data: RenderStateRowData::Type,
    out: *mut c_void,
) -> Result::Type {
    use RenderStateRowData as D;
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has.
    unsafe {
        let Some(it) = iterator.cast::<Rows>().as_ref() else {
            return Result::INVALID_VALUE;
        };
        let Some(row) = it.current() else {
            return Result::INVALID_VALUE;
        };
        match data {
            D::INVALID => Result::INVALID_VALUE,
            D::DIRTY => put(out, row.dirty),
            D::RAW => put(out, row.raw.cval()),
            D::CELLS => {
                let handle = setting::<RenderStateRowCells>(out);
                let Some(cells) = handle.and_then(|c| c.cast::<Cells>().as_mut()) else {
                    return Result::INVALID_VALUE;
                };
                let len = row.cells().len();
                let rows: *const EngineRow = (*it.state).row_data.as_ptr();
                *cells = Cells {
                    // From the state rather than from `row`, for the same reason as `Rows::state`.
                    row: rows.add(it.start + it.y),
                    palette: &raw const (*it.state).colors.palette,
                    len,
                    x: BEFORE,
                };
                Result::SUCCESS
            }
            D::SELECTION => {
                let Some(out) = out.cast::<RenderStateRowSelection>().as_mut() else {
                    return Result::INVALID_VALUE;
                };
                if !sized_ok::<RenderStateRowSelection>(out.size) {
                    return Result::INVALID_VALUE;
                }
                let Some([start_x, end_x]) = row.selection else {
                    return Result::NO_VALUE;
                };
                (out.start_x, out.end_x) = (start_x, end_x);
                Result::SUCCESS
            }
            D::CELLS_RAW => {
                // An engine cell is its bits, in a `repr(transparent)` struct.
                let cells = row.cells();
                put(
                    out,
                    CellsView {
                        ptr: cells.as_ptr().cast(),
                        len: cells.len(),
                    },
                )
            }
            D::VIEWPORT_Y => {
                let y = (*it.state).viewport_y(it.start + it.y);
                put(out, i32::try_from(y).unwrap_or(i32::MAX))
            }
            D::ID => {
                let id = row.id();
                put(
                    out,
                    RenderStateRowId {
                        bits: [id.serial, u64::from(id.y) + 1],
                    },
                )
            }
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_render_state_row_get_multi(
    iterator: RenderStateRowIterator,
    count: usize,
    keys: *const RenderStateRowData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_render_state_row_get(iterator, key, out)
        })
    }
}

pub unsafe extern "C" fn ghostty_render_state_row_set(
    iterator: RenderStateRowIterator,
    option: RenderStateRowOption::Type,
    value: *const c_void,
) -> Result::Type {
    match option {
        RenderStateRowOption::INVALID => return Result::INVALID_VALUE,
        RenderStateRowOption::DIRTY => {}
        _ => return Result::UNSUPPORTED,
    }
    // SAFETY: Upheld by the caller. This option points to a bool.
    unsafe {
        let row = iterator.cast::<Rows>().as_ref().and_then(|it| it.current());
        let (Some(row), Some(dirty)) = (row, setting::<bool>(value)) else {
            return Result::INVALID_VALUE;
        };
        row.dirty = dirty;
    }
    Result::SUCCESS
}

// Cells

pub unsafe extern "C" fn ghostty_render_state_row_cells_new(
    _allocator: *const Allocator,
    out_cells: *mut RenderStateRowCells,
) -> Result::Type {
    let cells = Cells {
        row: core::ptr::null(),
        palette: core::ptr::null(),
        len: 0,
        x: BEFORE,
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(out_cells, cells) }
}

pub unsafe extern "C" fn ghostty_render_state_row_cells_free(cells: RenderStateRowCells) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Cells, _>(cells) };
}

pub unsafe extern "C" fn ghostty_render_state_row_cells_next(cells: RenderStateRowCells) -> bool {
    // SAFETY: Upheld by the caller.
    let Some(it) = (unsafe { cells.cast::<Cells>().as_mut() }) else {
        return false;
    };
    let next = it.x.wrapping_add(1);
    if next >= it.len {
        return false;
    }
    it.x = next;
    true
}

pub unsafe extern "C" fn ghostty_render_state_row_cells_select(
    cells: RenderStateRowCells,
    x: u16,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    match unsafe { cells.cast::<Cells>().as_mut() } {
        Some(it) if usize::from(x) < it.len => it.x = x.into(),
        _ => return Result::INVALID_VALUE,
    }
    Result::SUCCESS
}

/// The cell's color from its style, with palette colors looked up.
fn color_of(color: Color, palette: &Palette) -> Option<Rgb> {
    match color {
        Color::None => None,
        Color::Palette(index) => Some(palette[usize::from(index)]),
        Color::Rgb(rgb) => Some(rgb),
    }
}

/// The cell's codepoints, or nothing if it has no text.
fn codepoints<'a>(row: &'a EngineRow, x: usize, cell: EngineCell) -> (Option<u32>, &'a [u32]) {
    if !cell.has_text() {
        return (None, &[]);
    }
    let extra = match cell.has_grapheme() {
        true => row.grapheme(x),
        false => &[],
    };
    (Some(cell.codepoint()), extra)
}

pub unsafe extern "C" fn ghostty_render_state_row_cells_get(
    cells: RenderStateRowCells,
    data: RenderStateRowCellsData::Type,
    out: *mut c_void,
) -> Result::Type {
    use RenderStateRowCellsData as D;
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has. The row and
    // palette are live once `len` is not zero.
    unsafe {
        let Some(it) = cells.cast::<Cells>().as_ref() else {
            return Result::INVALID_VALUE;
        };
        let x = it.x;
        if x >= it.len || out.is_null() {
            return Result::INVALID_VALUE;
        }
        let (row, palette) = (&*it.row, &*it.palette);
        let cell = row.cells()[x];
        match data {
            D::INVALID => Result::INVALID_VALUE,
            D::RAW => put(out, cell.cval()),
            D::STYLE => put(out, basic::style_c(&row.style(x))),
            D::GRAPHEMES_LEN => {
                let (first, extra) = codepoints(row, x, cell);
                put(out, first.map_or(0, |_| 1 + extra.len() as u32))
            }
            D::GRAPHEMES_BUF => {
                let out = &mut *out.cast::<CodepointBuffer>();
                let (first, extra) = codepoints(row, x, cell);
                let Some(first) = first else {
                    out.len = 0;
                    return Result::SUCCESS;
                };
                out.len = 1 + extra.len();
                if out.ptr.is_null() {
                    return Result::OUT_OF_SPACE;
                }
                // As many as fit are written, even when that is not all of them.
                let all = core::iter::once(first).chain(extra.iter().copied());
                for (i, cp) in all.take(out.cap).enumerate() {
                    out.ptr.add(i).write(cp);
                }
                if out.len > out.cap {
                    return Result::OUT_OF_SPACE;
                }
                Result::SUCCESS
            }
            D::BG_COLOR => {
                let color = match cell.content_tag() {
                    ContentTag::BgColorPalette => Some(palette[usize::from(cell.color_palette())]),
                    ContentTag::BgColorRgb => {
                        let (r, g, b) = cell.color_rgb();
                        Some(Rgb::new(r, g, b))
                    }
                    ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
                        color_of(row.style(x).bg_color, palette)
                    }
                };
                maybe(out, color.map(ColorRgb::from))
            }
            D::FG_COLOR => {
                let color = color_of(row.style(x).fg_color, palette);
                maybe(out, color.map(ColorRgb::from))
            }
            D::SELECTED => {
                let on = |[start, end]: [u16; 2]| (start.into()..=end.into()).contains(&x);
                put(out, row.selection.is_some_and(on))
            }
            D::HAS_STYLING => put(out, cell.has_styling()),
            D::GRAPHEMES_UTF8 => {
                let (first, extra) = codepoints(row, x, cell);
                utf8(first, extra, &mut *out.cast::<Buffer>())
            }
            _ => Result::UNSUPPORTED,
        }
    }
}

/// Write a cell's text as UTF-8, or report the length it needs.
///
/// # Safety
///
/// The buffer must be null or valid for writing `cap` bytes.
unsafe fn utf8(first: Option<u32>, extra: &[u32], out: &mut Buffer) -> Result::Type {
    out.len = 0;
    let all = || {
        let codepoints = first.into_iter().chain(extra.iter().copied());
        codepoints.map(char::from_u32)
    };
    let mut needed = 0;
    for c in all() {
        let Some(c) = c else {
            return Result::INVALID_VALUE;
        };
        needed += c.len_utf8();
    }
    out.len = needed;
    if needed == 0 {
        return Result::SUCCESS;
    }
    if out.ptr.is_null() || out.cap < needed {
        return Result::OUT_OF_SPACE;
    }
    let mut at = out.ptr;
    for c in all().flatten() {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        // SAFETY: The buffer has room for `needed` bytes, the total of these lengths.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            at = at.add(bytes.len());
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_render_state_row_cells_get_multi(
    cells: RenderStateRowCells,
    count: usize,
    keys: *const RenderStateRowCellsData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_render_state_row_cells_get(cells, key, out)
        })
    }
}

// Images

pub unsafe extern "C" fn ghostty_render_state_image_iterator_new(
    _allocator: *const Allocator,
    out_iterator: *mut RenderStateImageIterator,
) -> Result::Type {
    let images = Images {
        placements: core::ptr::null(),
        len: 0,
        next: 0,
        current: None,
    };
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(out_iterator, images) }
}

pub unsafe extern "C" fn ghostty_render_state_image_iterator_free(
    iterator: RenderStateImageIterator,
) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Images, _>(iterator) };
}

pub unsafe extern "C" fn ghostty_render_state_image_iterator_next(
    iterator: RenderStateImageIterator,
) -> bool {
    // SAFETY: Upheld by the caller. The placements are live until the state is updated.
    unsafe {
        let Some(it) = iterator.cast::<Images>().as_mut() else {
            return false;
        };
        it.current = (it.next < it.len).then(|| *it.placements.add(it.next));
        it.next += usize::from(it.current.is_some());
        it.current.is_some()
    }
}

pub unsafe extern "C" fn ghostty_render_state_image_get(
    iterator: RenderStateImageIterator,
    data: RenderStateImageData::Type,
    out: *mut c_void,
) -> Result::Type {
    use RenderStateImageData as D;
    if data == D::INVALID {
        return Result::INVALID_VALUE;
    }
    if !(D::PROTOCOL..=D::KITTY_KIND).contains(&data) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has.
    unsafe {
        let Some(p) = iterator.cast::<Images>().as_ref().and_then(|it| it.current) else {
            return Result::INVALID_VALUE;
        };
        let EngineProtocol::Kitty { kind, placement_id } = p.protocol;
        match data {
            D::PROTOCOL => put(out, ImageProtocol::KITTY),
            D::IMAGE_ID => put(out, p.image_id),
            D::IMAGE_GENERATION => put(out, p.image_generation),
            D::LAYER => put(
                out,
                match p.layer {
                    EngineLayer::BelowBackground => ImageLayer::BELOW_BACKGROUND,
                    EngineLayer::BelowText => ImageLayer::BELOW_TEXT,
                    EngineLayer::AboveText => ImageLayer::ABOVE_TEXT,
                },
            ),
            D::Z => put(out, p.z),
            D::VIEWPORT_COL => put(out, p.x),
            D::VIEWPORT_ROW => put(out, p.y),
            D::GRID_COLS => put(out, p.cols),
            D::GRID_ROWS => put(out, p.rows),
            D::CELL_OFFSET_X => put(out, p.offset_x),
            D::CELL_OFFSET_Y => put(out, p.offset_y),
            D::PIXEL_WIDTH => put(out, p.width),
            D::PIXEL_HEIGHT => put(out, p.height),
            D::SOURCE_X => put(out, p.source_x),
            D::SOURCE_Y => put(out, p.source_y),
            D::SOURCE_WIDTH => put(out, p.source_width),
            D::SOURCE_HEIGHT => put(out, p.source_height),
            D::KITTY_PLACEMENT_ID => put(out, placement_id),
            _ => put(
                out,
                match kind {
                    KittyPlacementKind::Virtual => RenderStateKittyPlacementKind::VIRTUAL,
                    KittyPlacementKind::Relative => RenderStateKittyPlacementKind::RELATIVE,
                    KittyPlacementKind::Fixed => RenderStateKittyPlacementKind::FIXED,
                },
            ),
        }
    }
}

pub unsafe extern "C" fn ghostty_render_state_image_get_multi(
    iterator: RenderStateImageIterator,
    count: usize,
    keys: *const RenderStateImageData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_render_state_image_get(iterator, key, out)
        })
    }
}
