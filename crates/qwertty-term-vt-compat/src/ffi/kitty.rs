//! Stored Kitty graphics: images, placements and animation.
//!
//! Ports `src/terminal/c/kitty_graphics.zig` at `vt-1.1.0`.

use super::support::{get_multi, put, setting, sized_ok};
use super::terminal::terminal_ref;
use super::*;
use core::ffi::c_void;
use qwertty_term_vt::kitty::TerminalGeometry;
use qwertty_term_vt::kitty::command::{Compression, Format};
use qwertty_term_vt::kitty::image::Image;
use qwertty_term_vt::kitty::storage::{ImageStorage, Location, Placement, PlacementKey};
use qwertty_term_vt::point::Tag;
use qwertty_term_vt::terminal::Terminal as EngineTerminal;

/// The placements stored when the iterator was filled, and the current one.
#[derive(Default)]
struct Placements {
    rest: std::vec::IntoIter<(PlacementKey, Placement)>,
    current: Option<(PlacementKey, Placement)>,
    layers: u32,
}

/// # Safety
///
/// `image` must be null or a handle whose storage has not changed since it was looked up.
unsafe fn image_ref<'a>(image: KittyGraphicsImage) -> Option<&'a Image> {
    // SAFETY: Upheld by the caller.
    unsafe { image.cast::<Image>().as_ref() }
}

/// The iterator's current placement.
///
/// # Safety
///
/// `iterator` must be null or a live handle.
unsafe fn current(iterator: KittyGraphicsPlacementIterator) -> Option<(PlacementKey, Placement)> {
    // SAFETY: Upheld by the caller.
    unsafe { iterator.cast::<Placements>().as_ref()?.current }
}

/// The active screen's images.
///
/// The handle is the terminal's own. A pointer to the images would stop being valid whenever
/// another call borrows the terminal, even one that leaves the images alone.
///
/// # Safety
///
/// `graphics` must be null or come from a live terminal, and the result must not outlive the C
/// call.
unsafe fn storage<'a>(graphics: KittyGraphics) -> Option<&'a mut ImageStorage> {
    // SAFETY: Upheld by the caller.
    unsafe { terminal_ref(graphics.cast()).map(|t| &mut t.screen_mut().kitty_images) }
}

/// The layer that a z-index puts an image in.
pub(super) fn layer_of(z: i32) -> ImageLayer::Type {
    if z < i32::MIN / 2 {
        ImageLayer::BELOW_BACKGROUND
    } else if z < 0 {
        ImageLayer::BELOW_TEXT
    } else {
        ImageLayer::ABOVE_TEXT
    }
}

const ALL_LAYERS: u32 = 0b111;

fn geometry(t: &EngineTerminal) -> TerminalGeometry {
    TerminalGeometry::new(t.cols(), t.rows(), t.width_px, t.height_px)
}

pub unsafe extern "C" fn ghostty_kitty_graphics_get(
    graphics: KittyGraphics,
    data: KittyGraphicsData::Type,
    out: *mut c_void,
) -> Result::Type {
    use KittyGraphicsData as D;
    // SAFETY: Upheld by the caller.
    unsafe {
        match (data, storage(graphics)) {
            (D::PLACEMENT_ITERATOR, Some(storage)) => {
                let handle = setting::<KittyGraphicsPlacementIterator>(out);
                let Some(it) = handle.and_then(|it| it.cast::<Placements>().as_mut()) else {
                    return Result::INVALID_VALUE;
                };
                let placements: Vec<_> = storage.placements.iter().map(|(k, p)| (*k, *p)).collect();
                it.rest = placements.into_iter();
                it.current = None;
                Result::SUCCESS
            }
            (D::GENERATION, Some(storage)) => put(out, storage.generation),
            (D::INVALID | D::PLACEMENT_ITERATOR | D::GENERATION, _) => Result::INVALID_VALUE,
            _ => Result::UNSUPPORTED,
        }
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_animation_tick(
    graphics: KittyGraphics,
    now_ms: u64,
    next_ms: *mut u64,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(storage), Some(next)) = (storage(graphics), next_ms.as_mut()) else {
            return Result::INVALID_VALUE;
        };
        // The engine returns a delay, and the C API a time.
        let Some(delay) = storage.animation_tick(now_ms) else {
            return Result::NO_VALUE;
        };
        *next = now_ms.saturating_add(delay);
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_kitty_graphics_image(
    graphics: KittyGraphics,
    image_id: u32,
) -> KittyGraphicsImage {
    // SAFETY: Upheld by the caller.
    let storage = unsafe { storage(graphics) };
    match storage.and_then(|s| s.images.get(&image_id)) {
        Some(image) => core::ptr::from_ref(image).cast(),
        None => core::ptr::null(),
    }
}

/// The byte length of the displayed frame, whether or not its pixels have arrived.
fn expected_len(image: &Image) -> usize {
    let animation = image.animation.as_ref();
    let frame = animation.and_then(|a| {
        let index = a.current_index.checked_sub(1)?;
        a.frames.get(usize::try_from(index).ok()?)
    });
    match frame {
        Some(frame) => frame.storage_size(),
        None => image.pending_len.unwrap_or(image.data.len()),
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_image_get(
    image: KittyGraphicsImage,
    data: KittyGraphicsImageData::Type,
    out: *mut c_void,
) -> Result::Type {
    use KittyGraphicsImageData as D;
    if data == D::INVALID {
        return Result::INVALID_VALUE;
    }
    if !(D::ID..=D::GENERATION).contains(&data) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has.
    unsafe {
        let Some(image) = image_ref(image) else {
            return Result::INVALID_VALUE;
        };
        match data {
            D::ID => put(out, image.id),
            D::NUMBER => put(out, image.number),
            D::WIDTH => put(out, image.width),
            D::HEIGHT => put(out, image.height),
            D::FORMAT => put(
                out,
                match image.format {
                    Format::Rgb => KittyImageFormat::RGB,
                    Format::Rgba => KittyImageFormat::RGBA,
                    Format::Png => KittyImageFormat::PNG,
                    Format::GrayAlpha => KittyImageFormat::GRAY_ALPHA,
                    Format::Gray => KittyImageFormat::GRAY,
                },
            ),
            D::COMPRESSION => put(
                out,
                match image.compression {
                    Compression::None => KittyImageCompression::NONE,
                    Compression::ZlibDeflate => KittyImageCompression::ZLIB_DEFLATE,
                },
            ),
            D::PIXELS => match image.render_data() {
                Some(_) if out.is_null() => Result::INVALID_VALUE,
                Some(pixels) => put(out, String::from(pixels)),
                None => Result::NO_VALUE,
            },
            D::EXPECTED_LEN => put(out, expected_len(image)),
            _ => put(out, image.generation),
        }
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_image_get_multi(
    image: KittyGraphicsImage,
    count: usize,
    keys: *const KittyGraphicsImageData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_kitty_graphics_image_get(image, key, out)
        })
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_iterator_new(
    _allocator: *const Allocator,
    out_iterator: *mut KittyGraphicsPlacementIterator,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { support::new_handle(out_iterator, Placements::default()) }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_iterator_free(
    iterator: KittyGraphicsPlacementIterator,
) {
    // SAFETY: Upheld by the caller.
    unsafe { support::free_handle::<Placements, _>(iterator) };
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_iterator_set(
    iterator: KittyGraphicsPlacementIterator,
    option: KittyGraphicsPlacementIteratorOption::Type,
    value: *const c_void,
) -> Result::Type {
    use KittyGraphicsPlacementIteratorOption as O;
    match option {
        O::INVALID => return Result::INVALID_VALUE,
        O::LAYER => {}
        _ => return Result::UNSUPPORTED,
    }
    // SAFETY: Upheld by the caller. This option points to a `u32`.
    unsafe {
        let layers = setting::<u32>(value).unwrap_or(0);
        match iterator.cast::<Placements>().as_mut() {
            Some(it) if layers & !ALL_LAYERS == 0 => it.layers = layers,
            _ => return Result::INVALID_VALUE,
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_next(
    iterator: KittyGraphicsPlacementIterator,
) -> bool {
    // SAFETY: Upheld by the caller.
    let Some(it) = (unsafe { iterator.cast::<Placements>().as_mut() }) else {
        return false;
    };
    let layers = it.layers;
    // At the end, the last placement stays current.
    let next = it
        .rest
        .find(|(_, p)| layers == 0 || layers & (1 << layer_of(p.z)) != 0);
    let found = next.is_some();
    it.current = next.or(it.current);
    found
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_get(
    iterator: KittyGraphicsPlacementIterator,
    data: KittyGraphicsPlacementData::Type,
    out: *mut c_void,
) -> Result::Type {
    use KittyGraphicsPlacementData as D;
    if data == D::INVALID {
        return Result::INVALID_VALUE;
    }
    if !(D::IMAGE_ID..=D::Z).contains(&data) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Upheld by the caller. Each key documents the type its out-pointer has.
    unsafe {
        let Some((key, p)) = current(iterator) else {
            return Result::INVALID_VALUE;
        };
        match data {
            D::IMAGE_ID => put(out, key.image_id),
            D::PLACEMENT_ID => put(out, key.placement_id.id),
            D::IS_VIRTUAL => put(out, matches!(p.location, Location::Virtual)),
            D::X_OFFSET => put(out, p.x_offset),
            D::Y_OFFSET => put(out, p.y_offset),
            D::SOURCE_X => put(out, p.source_x),
            D::SOURCE_Y => put(out, p.source_y),
            D::SOURCE_WIDTH => put(out, p.source_width),
            D::SOURCE_HEIGHT => put(out, p.source_height),
            D::COLUMNS => put(out, p.columns),
            D::ROWS => put(out, p.rows),
            _ => put(out, p.z),
        }
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_get_multi(
    iterator: KittyGraphicsPlacementIterator,
    count: usize,
    keys: *const KittyGraphicsPlacementData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_kitty_graphics_placement_get(iterator, key, out)
        })
    }
}

/// What the geometry functions work on.
struct Placed<'a> {
    terminal: &'a EngineTerminal,
    image: &'a Image,
    placement: Placement,
}

/// # Safety
///
/// Each handle must be null or live, as for the functions that take them.
unsafe fn placed<'a>(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
) -> Option<Placed<'a>> {
    // SAFETY: Upheld by the caller.
    unsafe {
        Some(Placed {
            terminal: terminal_ref(terminal)?,
            image: image_ref(image)?,
            placement: current(iterator)?.1,
        })
    }
}

/// Write two values, or neither.
///
/// # Safety
///
/// The pointers must be null or writable.
unsafe fn pair<T>(a: *mut T, b: *mut T, values: Option<(T, T)>) -> Result::Type {
    // SAFETY: Upheld by the caller.
    match (values, unsafe { a.as_mut() }, unsafe { b.as_mut() }) {
        (Some(values), Some(a), Some(b)) => (*a, *b) = values,
        _ => return Result::INVALID_VALUE,
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_rect(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(p), Some(out)) = (placed(iterator, image, terminal), out_selection.as_mut())
        else {
            return Result::INVALID_VALUE;
        };
        let pages = p.terminal.screen().pages();
        let Some(rect) = p.placement.rect(pages, p.image, &geometry(p.terminal)) else {
            return Result::NO_VALUE;
        };
        *out = Selection {
            start: grid::ref_c(rect.top_left),
            end: grid::ref_c(rect.bottom_right),
            rectangle: true,
        };
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_pixel_size(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
    out_width: *mut u32,
    out_height: *mut u32,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let size = placed(iterator, image, terminal)
            .map(|p| p.placement.pixel_size(p.image, &geometry(p.terminal)));
        pair(out_width, out_height, size)
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_grid_size(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
    out_cols: *mut u32,
    out_rows: *mut u32,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let size = placed(iterator, image, terminal)
            .map(|p| p.placement.grid_size(p.image, &geometry(p.terminal)));
        pair(out_cols, out_rows, size)
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_viewport_pos(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
    out_col: *mut i32,
    out_row: *mut i32,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(p) = placed(iterator, image, terminal) else {
            return Result::INVALID_VALUE;
        };
        if out_col.is_null() || out_row.is_null() {
            return Result::INVALID_VALUE;
        }
        match viewport_pos(&p) {
            Some((col, row, true)) => pair(out_col, out_row, Some((col, row))),
            _ => Result::NO_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_source_rect(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    out_x: *mut u32,
    out_y: *mut u32,
    out_width: *mut u32,
    out_height: *mut u32,
) -> Result::Type {
    let outs = [out_x, out_y, out_width, out_height];
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(image), Some((_, p))) = (image_ref(image), current(iterator)) else {
            return Result::INVALID_VALUE;
        };
        if outs.iter().any(|out| out.is_null()) {
            return Result::INVALID_VALUE;
        }
        let source = p.source_rect(image);
        for (out, value) in outs
            .into_iter()
            .zip([source.x, source.y, source.width, source.height])
        {
            out.write(value);
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_kitty_graphics_placement_render_info(
    iterator: KittyGraphicsPlacementIterator,
    image: KittyGraphicsImage,
    terminal: Terminal,
    out_info: *mut KittyGraphicsPlacementRenderInfo,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(p), Some(out)) = (placed(iterator, image, terminal), out_info.as_mut()) else {
            return Result::INVALID_VALUE;
        };
        if !sized_ok::<KittyGraphicsPlacementRenderInfo>(out.size) {
            return Result::INVALID_VALUE;
        }
        let geo = geometry(p.terminal);
        let (pixel_width, pixel_height) = p.placement.pixel_size(p.image, &geo);
        let (grid_cols, grid_rows) = p.placement.grid_size(p.image, &geo);
        let (viewport_col, viewport_row, viewport_visible) =
            viewport_pos(&p).unwrap_or((0, 0, false));
        let source = p.placement.source_rect(p.image);
        *out = KittyGraphicsPlacementRenderInfo {
            size: out.size,
            pixel_width,
            pixel_height,
            grid_cols,
            grid_rows,
            viewport_col,
            viewport_row,
            viewport_visible,
            source_x: source.x,
            source_y: source.y,
            source_width: source.width,
            source_height: source.height,
        };
    }
    Result::SUCCESS
}

/// The column and row of a placement in the viewport, and whether any of it shows.
///
/// The position can be negative. Virtual placements, and those relative to one, have none.
fn viewport_pos(p: &Placed<'_>) -> Option<(i32, i32, bool)> {
    let screen = p.terminal.screen();
    let (pin, dx, dy) = match p.placement.location {
        Location::Pin(pin) => (pin, 0, 0),
        Location::Virtual => return None,
        Location::Relative(rel) => {
            let chain = screen.kitty_images.resolve_chain(rel)?;
            let Location::Pin(pin) = chain.root.location else {
                return None;
            };
            (pin, chain.horizontal_offset, chain.vertical_offset)
        }
    };
    // SAFETY: A stored placement's pin is tracked by this screen's page list.
    let pin = unsafe { *pin };
    if pin.garbage {
        return None;
    }
    let pages = screen.pages();
    let row_of = |pin| {
        let point = pages.point_from_pin(Tag::Screen, pin)?;
        Some(i64::from(point.coord.y))
    };
    // Bounded by the grid, apart from the offsets, which saturate.
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let row = clamp(row_of(pin)? - row_of(pages.get_top_left(Tag::Viewport))? + i64::from(dy));
    let col = i32::from(pin.x()).saturating_add(dx);

    let (cols, rows) = p.placement.grid_size(p.image, &geometry(p.terminal));
    let visible = i64::from(row) + i64::from(rows) > 0
        && row < i32::from(p.terminal.rows())
        && i64::from(col) + i64::from(cols) > 0
        && col < i32::from(p.terminal.cols());
    Some((col, row, visible))
}
