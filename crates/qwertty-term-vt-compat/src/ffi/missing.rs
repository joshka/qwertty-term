//! Functions that are not implemented yet. Each reports failure and does nothing.
//!
//! Move a function out of here when it gets a real implementation.

use super::*;

/// What a missing function returns.
trait Missing {
    fn missing() -> Self;
}

macro_rules! missing {
    ($($name:ident($($param:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(#[allow(unused_variables, reason = "not implemented yet")]
        pub unsafe extern "C" fn $name($($param: $ty),*) $(-> $ret)? {
            Missing::missing()
        })*
    };
}

impl Missing for () {
    fn missing() -> Self {}
}
impl Missing for bool {
    fn missing() -> Self {
        false
    }
}
impl Missing for Result::Type {
    fn missing() -> Self {
        Result::UNSUPPORTED
    }
}
impl Missing for usize {
    fn missing() -> Self {
        0
    }
}
impl Missing for u8 {
    fn missing() -> Self {
        0
    }
}
impl Missing for u16 {
    fn missing() -> Self {
        0
    }
}
impl Missing for u32 {
    fn missing() -> Self {
        0
    }
}
impl Missing for f64 {
    fn missing() -> Self {
        0.0
    }
}
macro_rules! missing_default {
    ($($ty:ty),*) => {
        $(impl Missing for $ty {
            fn missing() -> Self {
                Self::default()
            }
        })*
    };
}
missing_default!(MousePosition, String, KeyEventWin32);
impl<T> Missing for *const T {
    fn missing() -> Self {
        core::ptr::null()
    }
}
impl<T> Missing for *mut T {
    fn missing() -> Self {
        core::ptr::null_mut()
    }
}

#[rustfmt::skip]
missing! {
    ghostty_type_json() -> *const ::core::ffi::c_char;
    ghostty_grid_ref_cell(ref_: *const GridRef, out_cell: *mut Cell) -> Result::Type;
    ghostty_grid_ref_row(ref_: *const GridRef, out_row: *mut Row) -> Result::Type;
    ghostty_grid_ref_graphemes(ref_: *const GridRef, buf: *mut u32, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_grid_ref_hyperlink_uri(ref_: *const GridRef, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_grid_ref_style(ref_: *const GridRef, out_style: *mut Style) -> Result::Type;
    ghostty_selection_gesture_event_new(allocator: *const Allocator, out_event: *mut SelectionGestureEvent, type_: SelectionGestureEventType::Type) -> Result::Type;
    ghostty_selection_gesture_event_free(event: SelectionGestureEvent);
    ghostty_selection_gesture_event_set(event: SelectionGestureEvent, option: SelectionGestureEventOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_selection_gesture_event(gesture: SelectionGesture, terminal: Terminal, event: SelectionGestureEvent, out_selection: *mut Selection) -> Result::Type;
    ghostty_selection_gesture_new(allocator: *const Allocator, out_gesture: *mut SelectionGesture) -> Result::Type;
    ghostty_selection_gesture_free(gesture: SelectionGesture, terminal: Terminal);
    ghostty_selection_gesture_reset(gesture: SelectionGesture, terminal: Terminal);
    ghostty_selection_gesture_get(gesture: SelectionGesture, terminal: Terminal, data: SelectionGestureData::Type, value: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_selection_gesture_get_multi(gesture: SelectionGesture, terminal: Terminal, count: usize, keys: *const SelectionGestureData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_terminal_select_word(terminal: Terminal, options: *const TerminalSelectWordOptions, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_select_word_between(terminal: Terminal, options: *const TerminalSelectWordBetweenOptions, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_select_line(terminal: Terminal, options: *const TerminalSelectLineOptions, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_select_all(terminal: Terminal, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_select_output(terminal: Terminal, ref_: *const GridRef, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_selection_adjust(terminal: Terminal, selection: *mut Selection, adjustment: SelectionAdjust::Type) -> Result::Type;
    ghostty_terminal_selection_order(terminal: Terminal, selection: *const Selection, out_order: *mut SelectionOrder::Type) -> Result::Type;
    ghostty_terminal_selection_ordered(terminal: Terminal, selection: *const Selection, desired: SelectionOrder::Type, out_selection: *mut Selection) -> Result::Type;
    ghostty_terminal_selection_contains(terminal: Terminal, selection: *const Selection, point: Point, out_contains: *mut bool) -> Result::Type;
    ghostty_terminal_selection_equal(terminal: Terminal, a: *const Selection, b: *const Selection, out_equal: *mut bool) -> Result::Type;
    ghostty_osc_new(allocator: *const Allocator, parser: *mut OscParser) -> Result::Type;
    ghostty_osc_free(parser: OscParser);
    ghostty_osc_reset(parser: OscParser);
    ghostty_osc_set(parser: OscParser, option: OscOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_osc_next(parser: OscParser, byte: u8);
    ghostty_osc_end(parser: OscParser, terminator: u8) -> OscCommand;
    ghostty_osc_command_type(command: OscCommand) -> OscCommandType::Type;
    ghostty_osc_command_data(command: OscCommand, data: OscCommandData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_kitty_graphics_get(graphics: KittyGraphics, data: KittyGraphicsData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_kitty_graphics_animation_tick(graphics: KittyGraphics, now_ms: u64, next_ms: *mut u64) -> Result::Type;
    ghostty_kitty_graphics_image(graphics: KittyGraphics, image_id: u32) -> KittyGraphicsImage;
    ghostty_kitty_graphics_image_get(image: KittyGraphicsImage, data: KittyGraphicsImageData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_kitty_graphics_image_get_multi(image: KittyGraphicsImage, count: usize, keys: *const KittyGraphicsImageData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_kitty_graphics_placement_iterator_new(allocator: *const Allocator, out_iterator: *mut KittyGraphicsPlacementIterator) -> Result::Type;
    ghostty_kitty_graphics_placement_iterator_free(iterator: KittyGraphicsPlacementIterator);
    ghostty_kitty_graphics_placement_iterator_set(iterator: KittyGraphicsPlacementIterator, option: KittyGraphicsPlacementIteratorOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_kitty_graphics_placement_next(iterator: KittyGraphicsPlacementIterator) -> bool;
    ghostty_kitty_graphics_placement_get(iterator: KittyGraphicsPlacementIterator, data: KittyGraphicsPlacementData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_kitty_graphics_placement_get_multi(iterator: KittyGraphicsPlacementIterator, count: usize, keys: *const KittyGraphicsPlacementData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_kitty_graphics_placement_rect(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, terminal: Terminal, out_selection: *mut Selection) -> Result::Type;
    ghostty_kitty_graphics_placement_pixel_size(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, terminal: Terminal, out_width: *mut u32, out_height: *mut u32) -> Result::Type;
    ghostty_kitty_graphics_placement_grid_size(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, terminal: Terminal, out_cols: *mut u32, out_rows: *mut u32) -> Result::Type;
    ghostty_kitty_graphics_placement_viewport_pos(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, terminal: Terminal, out_col: *mut i32, out_row: *mut i32) -> Result::Type;
    ghostty_kitty_graphics_placement_source_rect(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, out_x: *mut u32, out_y: *mut u32, out_width: *mut u32, out_height: *mut u32) -> Result::Type;
    ghostty_kitty_graphics_placement_render_info(iterator: KittyGraphicsPlacementIterator, image: KittyGraphicsImage, terminal: Terminal, out_info: *mut KittyGraphicsPlacementRenderInfo) -> Result::Type;
    ghostty_terminal_vt_write_until(terminal: Terminal, data: *const u8, len: usize, boundaries: u32, out: *mut TerminalWriteStop) -> Result::Type;
    ghostty_terminal_continuation_write(terminal: Terminal, writer: Writer) -> Result::Type;
    ghostty_terminal_continuation_buf(terminal: Terminal, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_terminal_continuation_alloc(terminal: Terminal, allocator: *const Allocator, out_ptr: *mut *mut u8, out_len: *mut usize) -> Result::Type;
    ghostty_terminal_compression_activity(terminal: Terminal, out_activity: *mut u64) -> Result::Type;
    ghostty_terminal_compress(terminal: Terminal, mode: TerminalCompressionMode::Type, out_result: *mut TerminalCompressionResult::Type) -> Result::Type;
    ghostty_terminal_grid_ref(terminal: Terminal, point: Point, out_ref: *mut GridRef) -> Result::Type;
    ghostty_terminal_grid_ref_track(terminal: Terminal, point: Point, out_ref: *mut TrackedGridRef) -> Result::Type;
    ghostty_terminal_point_from_grid_ref(terminal: Terminal, ref_: *const GridRef, tag: PointTag::Type, out: *mut PointCoordinate) -> Result::Type;
    ghostty_formatter_terminal_new(allocator: *const Allocator, formatter: *mut Formatter, terminal: Terminal) -> Result::Type;
    ghostty_formatter_set(formatter: Formatter, option: FormatterOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_formatter_get(formatter: Formatter, option: FormatterOption::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_formatter_format(formatter: Formatter, writer: Writer) -> Result::Type;
    ghostty_formatter_format_buf(formatter: Formatter, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_formatter_format_alloc(formatter: Formatter, allocator: *const Allocator, out_ptr: *mut *mut u8, out_len: *mut usize) -> Result::Type;
    ghostty_formatter_free(formatter: Formatter);
    ghostty_render_state_new(allocator: *const Allocator, state: *mut RenderState) -> Result::Type;
    ghostty_render_state_free(state: RenderState);
    ghostty_render_state_update(state: RenderState, terminal: Terminal) -> Result::Type;
    ghostty_render_state_begin_update(state: RenderState, terminal: Terminal) -> Result::Type;
    ghostty_render_state_end_update(state: RenderState) -> Result::Type;
    ghostty_render_state_clean(state: RenderState) -> Result::Type;
    ghostty_render_state_get(state: RenderState, data: RenderStateData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_get_multi(state: RenderState, count: usize, keys: *const RenderStateData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_render_state_set(state: RenderState, option: RenderStateOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_row_iterator_new(allocator: *const Allocator, out_iterator: *mut RenderStateRowIterator) -> Result::Type;
    ghostty_render_state_row_iterator_free(iterator: RenderStateRowIterator);
    ghostty_render_state_row_iterator_next(iterator: RenderStateRowIterator) -> bool;
    ghostty_render_state_row_iterator_next_dirty(iterator: RenderStateRowIterator, out_y: *mut u16) -> bool;
    ghostty_render_state_row_get(iterator: RenderStateRowIterator, data: RenderStateRowData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_row_get_multi(iterator: RenderStateRowIterator, count: usize, keys: *const RenderStateRowData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_render_state_row_set(iterator: RenderStateRowIterator, option: RenderStateRowOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_row_cells_new(allocator: *const Allocator, out_cells: *mut RenderStateRowCells) -> Result::Type;
    ghostty_render_state_row_cells_next(cells: RenderStateRowCells) -> bool;
    ghostty_render_state_row_cells_select(cells: RenderStateRowCells, x: u16) -> Result::Type;
    ghostty_render_state_row_cells_get(cells: RenderStateRowCells, data: RenderStateRowCellsData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_row_cells_get_multi(cells: RenderStateRowCells, count: usize, keys: *const RenderStateRowCellsData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_render_state_row_cells_free(cells: RenderStateRowCells);
    ghostty_render_state_image_iterator_new(allocator: *const Allocator, out_iterator: *mut RenderStateImageIterator) -> Result::Type;
    ghostty_render_state_image_iterator_free(iterator: RenderStateImageIterator);
    ghostty_render_state_image_iterator_next(iterator: RenderStateImageIterator) -> bool;
    ghostty_render_state_image_get(iterator: RenderStateImageIterator, data: RenderStateImageData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_render_state_image_get_multi(iterator: RenderStateImageIterator, count: usize, keys: *const RenderStateImageData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_tracked_grid_ref_free(ref_: TrackedGridRef);
    ghostty_tracked_grid_ref_has_value(ref_: TrackedGridRef) -> bool;
    ghostty_tracked_grid_ref_point(ref_: TrackedGridRef, tag: PointTag::Type, out_point: *mut PointCoordinate) -> Result::Type;
    ghostty_tracked_grid_ref_set(ref_: TrackedGridRef, terminal: Terminal, point: Point) -> Result::Type;
    ghostty_tracked_grid_ref_snapshot(ref_: TrackedGridRef, out_ref: *mut GridRef) -> Result::Type;
    ghostty_sgr_new(allocator: *const Allocator, parser: *mut SgrParser) -> Result::Type;
    ghostty_sgr_free(parser: SgrParser);
    ghostty_sgr_reset(parser: SgrParser);
    ghostty_sgr_set_params(parser: SgrParser, params: *const u16, separators: *const ::core::ffi::c_char, len: usize) -> Result::Type;
    ghostty_sgr_next(parser: SgrParser, attr: *mut SgrAttribute) -> bool;
    ghostty_sgr_unknown_full(unknown: SgrUnknown, ptr: *mut *const u16) -> usize;
    ghostty_sgr_unknown_partial(unknown: SgrUnknown, ptr: *mut *const u16) -> usize;
    ghostty_sgr_attribute_tag(attr: *const SgrAttribute) -> SgrAttributeTag::Type;
    ghostty_sgr_attribute_value(attr: *mut SgrAttribute) -> *mut SgrAttributeValue;
    ghostty_terminal_paste(terminal: Terminal, paste: *const Paste, out_pasted: *mut bool) -> Result::Type;
    ghostty_paste_is_safe(data: *const ::core::ffi::c_char, len: usize) -> bool;
    ghostty_paste_encode(data: *mut ::core::ffi::c_char, data_len: usize, bracketed: bool, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_search_new(allocator: *const Allocator, out_search: *mut Search, terminal: Terminal) -> Result::Type;
    ghostty_search_free(search: Search);
    ghostty_search_tick(search: Search, out_status: *mut SearchStatus::Type) -> Result::Type;
    ghostty_search_feed(search: Search) -> Result::Type;
    ghostty_search_run(search: Search) -> Result::Type;
    ghostty_search_select_next(search: Search) -> Result::Type;
    ghostty_search_select_prev(search: Search) -> Result::Type;
    ghostty_search_set(search: Search, option: SearchOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_search_get(search: Search, data: SearchData::Type, value: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_search_get_multi(search: Search, count: usize, keys: *const SearchData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
    ghostty_snapshot_encode(terminal: Terminal, writer: Writer) -> Result::Type;
    ghostty_snapshot_encode_buf(terminal: Terminal, buf: *mut u8, buf_len: usize, out_written: *mut usize) -> Result::Type;
    ghostty_snapshot_encode_alloc(terminal: Terminal, allocator: *const Allocator, out_ptr: *mut *mut u8, out_len: *mut usize) -> Result::Type;
    ghostty_snapshot_decoder_new(allocator: *const Allocator, decoder: *mut SnapshotDecoder, reader: Reader) -> Result::Type;
    ghostty_snapshot_decoder_new_buf(allocator: *const Allocator, decoder: *mut SnapshotDecoder, ptr: *const u8, len: usize) -> Result::Type;
    ghostty_snapshot_decoder_free(decoder: SnapshotDecoder);
    ghostty_snapshot_decoder_set(decoder: SnapshotDecoder, option: SnapshotDecoderOption::Type, value: *const ::core::ffi::c_void) -> Result::Type;
    ghostty_snapshot_decoder_ready(decoder: SnapshotDecoder, terminal: *mut Terminal) -> Result::Type;
    ghostty_snapshot_decoder_next(decoder: SnapshotDecoder) -> Result::Type;
    ghostty_snapshot_decoder_decode(decoder: SnapshotDecoder, terminal: *mut Terminal) -> Result::Type;
    ghostty_snapshot_decoder_get(decoder: SnapshotDecoder, data: SnapshotDecoderData::Type, out: *mut ::core::ffi::c_void) -> Result::Type;
    ghostty_snapshot_decoder_get_multi(decoder: SnapshotDecoder, count: usize, keys: *const SnapshotDecoderData::Type, values: *mut *mut ::core::ffi::c_void, out_written: *mut usize) -> Result::Type;
}
