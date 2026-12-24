//! The sessions on libghostty-vt 1.1.0.

mod c {
    use std::ffi::{c_char, c_void};

    pub use libghostty_vt::ffi::*;

    // These hide the functions of the same name above, so only the types are shared. The
    // `qwertty-term-vt-compat` crate checks that its types and signatures match the C headers.
    unsafe extern "C" {
        pub fn ghostty_terminal_new(
            allocator: *const Allocator,
            terminal: *mut Terminal,
            cols: u16,
            rows: u16,
        ) -> Result::Type;
        pub fn ghostty_terminal_free(terminal: Terminal);
        pub fn ghostty_terminal_vt_write(terminal: Terminal, data: *const u8, len: usize);
        pub fn ghostty_terminal_resize(
            terminal: Terminal,
            cols: u16,
            rows: u16,
            cell_width_px: u32,
            cell_height_px: u32,
        ) -> Result::Type;
        pub fn ghostty_terminal_get(
            terminal: Terminal,
            data: TerminalData::Type,
            out: *mut c_void,
        ) -> Result::Type;
        pub fn ghostty_terminal_scroll_viewport(
            terminal: Terminal,
            behavior: TerminalScrollViewport,
        ) -> Result::Type;
        pub fn ghostty_terminal_grid_ref(
            terminal: Terminal,
            point: Point,
            out_ref: *mut GridRef,
        ) -> Result::Type;
        pub fn ghostty_terminal_point_from_grid_ref(
            terminal: Terminal,
            ref_: *const GridRef,
            tag: PointTag::Type,
            out: *mut PointCoordinate,
        ) -> Result::Type;
        pub fn ghostty_search_new(
            allocator: *const Allocator,
            out_search: *mut Search,
            terminal: Terminal,
        ) -> Result::Type;
        pub fn ghostty_search_free(search: Search);
        pub fn ghostty_search_tick(
            search: Search,
            out_status: *mut SearchStatus::Type,
        ) -> Result::Type;
        pub fn ghostty_search_feed(search: Search) -> Result::Type;
        pub fn ghostty_search_run(search: Search) -> Result::Type;
        pub fn ghostty_search_select_next(search: Search) -> Result::Type;
        pub fn ghostty_search_select_prev(search: Search) -> Result::Type;
        pub fn ghostty_search_set(
            search: Search,
            option: SearchOption::Type,
            value: *const c_void,
        ) -> Result::Type;
        pub fn ghostty_search_get(
            search: Search,
            data: SearchData::Type,
            value: *mut c_void,
        ) -> Result::Type;
        pub fn ghostty_selection_gesture_event_new(
            allocator: *const Allocator,
            out_event: *mut SelectionGestureEvent,
            type_: SelectionGestureEventType::Type,
        ) -> Result::Type;
        pub fn ghostty_selection_gesture_event_free(event: SelectionGestureEvent);
        pub fn ghostty_selection_gesture_event_set(
            event: SelectionGestureEvent,
            option: SelectionGestureEventOption::Type,
            value: *const c_void,
        ) -> Result::Type;
        pub fn ghostty_selection_gesture_event(
            gesture: SelectionGesture,
            terminal: Terminal,
            event: SelectionGestureEvent,
            out_selection: *mut Selection,
        ) -> Result::Type;
        pub fn ghostty_selection_gesture_new(
            allocator: *const Allocator,
            out_gesture: *mut SelectionGesture,
        ) -> Result::Type;
        pub fn ghostty_selection_gesture_free(gesture: SelectionGesture, terminal: Terminal);
        pub fn ghostty_selection_gesture_reset(gesture: SelectionGesture, terminal: Terminal);
        pub fn ghostty_selection_gesture_get(
            gesture: SelectionGesture,
            terminal: Terminal,
            data: SelectionGestureData::Type,
            value: *mut c_void,
        ) -> Result::Type;
        pub fn ghostty_sgr_new(allocator: *const Allocator, parser: *mut SgrParser)
        -> Result::Type;
        pub fn ghostty_sgr_free(parser: SgrParser);
        pub fn ghostty_sgr_reset(parser: SgrParser);
        pub fn ghostty_sgr_set_params(
            parser: SgrParser,
            params: *const u16,
            separators: *const c_char,
            len: usize,
        ) -> Result::Type;
        pub fn ghostty_sgr_next(parser: SgrParser, attr: *mut SgrAttribute) -> bool;
        pub fn ghostty_sgr_unknown_full(unknown: SgrUnknown, ptr: *mut *const u16) -> usize;
        pub fn ghostty_sgr_unknown_partial(unknown: SgrUnknown, ptr: *mut *const u16) -> usize;
        pub fn ghostty_sgr_attribute_tag(attr: *const SgrAttribute) -> SgrAttributeTag::Type;
        pub fn ghostty_sgr_attribute_value(attr: *mut SgrAttribute) -> *mut SgrAttributeValue;
        pub fn ghostty_osc_new(allocator: *const Allocator, parser: *mut OscParser)
        -> Result::Type;
        pub fn ghostty_osc_free(parser: OscParser);
        pub fn ghostty_osc_reset(parser: OscParser);
        pub fn ghostty_osc_set(
            parser: OscParser,
            option: OscOption::Type,
            value: *const c_void,
        ) -> Result::Type;
        pub fn ghostty_osc_next(parser: OscParser, byte: u8);
        pub fn ghostty_osc_end(parser: OscParser, terminator: u8) -> OscCommand;
        pub fn ghostty_osc_command_type(command: OscCommand) -> OscCommandType::Type;
        pub fn ghostty_osc_command_data(
            command: OscCommand,
            data: OscCommandData::Type,
            out: *mut c_void,
        ) -> Result::Type;
    }
}

#[path = "sessions.rs"]
pub mod sessions;
