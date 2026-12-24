//! Random sessions with the C API that write down everything it returns.
//!
//! `c` is the API of one engine. Every call gets handles that the session made and has not freed,
//! and pointers to values that outlive it, which is what the API asks for.

use std::ffi::c_void;
use std::fmt::Write as _;
use std::ptr::{null, null_mut};

use super::c;

/// Random numbers that depend only on the session.
struct Random(u64);

impl Random {
    fn new(session: u64) -> Self {
        Self((session + 7).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 5) % end
    }

    /// Whether something that happens one time in `n` happens.
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

macro_rules! note {
    ($out:expr, $($text:tt)*) => {
        write!($out, $($text)*).expect("writing to a string")
    };
}

/// Pointer to an option's value.
fn value<T>(value: &T) -> *const c_void {
    (&raw const *value).cast()
}

/// Pointer to where a result goes.
fn out<T>(value: &mut T) -> *mut c_void {
    (&raw mut *value).cast()
}

struct Terminal(c::Terminal);

impl Terminal {
    fn new(cols: u16, rows: u16) -> Self {
        let mut terminal = null_mut();
        // SAFETY: `terminal` holds the result.
        let result = unsafe { c::ghostty_terminal_new(null(), &mut terminal, cols, rows) };
        assert_eq!(result, 0);
        Self(terminal)
    }

    fn write(&self, bytes: &[u8]) {
        // SAFETY: see the module.
        unsafe { c::ghostty_terminal_vt_write(self.0, bytes.as_ptr(), bytes.len()) }
    }

    fn resize(&self, cols: u16, rows: u16) {
        // SAFETY: see the module.
        unsafe { c::ghostty_terminal_resize(self.0, cols, rows, 10, 20) };
    }

    fn cols(&self) -> u16 {
        let mut cols = 0u16;
        // SAFETY: the number of columns is a `u16`.
        unsafe { c::ghostty_terminal_get(self.0, c::TerminalData::COLS, out(&mut cols)) };
        cols
    }

    /// The reference to a cell on the screen, if it has one.
    fn cell(&self, x: u16, y: u32) -> Option<c::GridRef> {
        let mut point = c::Point {
            tag: c::PointTag::VIEWPORT,
            ..Default::default()
        };
        point.value.coordinate = c::PointCoordinate { x, y };
        let mut cell = c::GridRef::default();
        // SAFETY: `cell` holds the result.
        let result = unsafe { c::ghostty_terminal_grid_ref(self.0, point, &mut cell) };
        (result == 0).then_some(cell)
    }

    /// Where a reference points, from the top of the history.
    fn point(&self, cell: &c::GridRef) -> String {
        let mut point = c::PointCoordinate { x: 99, y: 99 };
        let screen = c::PointTag::SCREEN;
        // SAFETY: the reference is new, and `point` holds the result.
        let result =
            unsafe { c::ghostty_terminal_point_from_grid_ref(self.0, cell, screen, &mut point) };
        format!("{result}:{},{}", point.x, point.y)
    }

    fn selection(&self, selection: &c::Selection) -> String {
        let (start, end) = (self.point(&selection.start), self.point(&selection.end));
        format!("{start}-{end} rectangle {}", selection.rectangle)
    }

    fn scrollbar(&self) -> String {
        let mut scrollbar = [0u64; 4];
        // SAFETY: the scrollbar is three numbers of 64 bits.
        unsafe { c::ghostty_terminal_get(self.0, c::TerminalData::SCROLLBAR, out(&mut scrollbar)) };
        format!("{scrollbar:?}")
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: nothing uses the handle after this.
        unsafe { c::ghostty_terminal_free(self.0) }
    }
}

/// The text of `string`, which is allowed to be null.
///
/// # Safety
///
/// It must be null or point to its bytes.
unsafe fn bytes(string: &c::String) -> String {
    if string.ptr.is_null() {
        return "null".to_string();
    }
    // SAFETY: upheld by the caller.
    let bytes = unsafe { std::slice::from_raw_parts(string.ptr, string.len) };
    format!("{:?}", bytes.escape_ascii().to_string())
}

/// Search while the text, the size, the scroll position and what to look for change.
pub fn search(session: u64) -> String {
    let mut random = Random::new(session);
    let mut log = String::new();
    let (cols, rows) = (random.below(20) as u16 + 3, random.below(6) as u16 + 2);
    note!(log, "{cols}x{rows}");
    let terminal = Terminal::new(cols, rows);
    let mut search = null_mut();
    // SAFETY: here and below, see the module.
    unsafe {
        c::ghostty_search_new(null(), &mut search, terminal.0);
        let find = |text: &str| {
            let text = c::String {
                ptr: text.as_ptr(),
                len: text.len(),
            };
            c::ghostty_search_set(search, c::SearchOption::NEEDLE, value(&text))
        };
        for step in 0..25 {
            note!(log, "\n{step}:");
            match random.below(16) {
                0..=5 => {
                    for _ in 0..random.below(20) {
                        terminal.write(random.pick(&[
                            b"\r\n",
                            b"ab",
                            b"AB",
                            b"abab",
                            "あab".as_bytes(),
                            b"xyz ",
                            b"\x1b[H",
                            b"\x1b[2J",
                            b"\x1b[3;1H",
                            b"aba\r\nb",
                        ]));
                    }
                }
                6 => terminal.write(b"\x1b[?1049h"),
                7 => terminal.write(b"\x1b[?1049l"),
                8 => terminal.resize(random.below(20) as u16 + 3, random.below(6) as u16 + 2),
                9 => {
                    let mut scroll = c::TerminalScrollViewport {
                        tag: c::TerminalScrollViewportTag::DELTA,
                        ..Default::default()
                    };
                    scroll.value.delta = random.below(9) as isize - 4;
                    c::ghostty_terminal_scroll_viewport(terminal.0, scroll);
                }
                10 => {
                    let text = random.pick(&["ab", "AB", "b\0a", "x", "あ", "bab", ""]);
                    note!(log, " find {text:?} {}", find(text));
                }
                11 => {
                    let scroll = random.below(3) as i32;
                    let option = c::SearchOption::SELECT_SCROLL;
                    let result = c::ghostty_search_set(search, option, value(&scroll));
                    note!(log, " scroll {scroll} {result}");
                }
                12 => {
                    let mut status = -1;
                    let result = c::ghostty_search_tick(search, &mut status);
                    note!(log, " tick {result} {status}");
                }
                13 => note!(log, " feed {}", c::ghostty_search_feed(search)),
                14 => terminal.write(b"\x1bc"),
                _ => {}
            }
            if step == 2 {
                find("ab");
            }
            if random.one_in(2) {
                note!(log, " run {}", c::ghostty_search_run(search));
                if random.one_in(2) {
                    for _ in 0..random.below(4) {
                        if random.one_in(3) {
                            note!(log, " previous {}", c::ghostty_search_select_prev(search));
                        } else {
                            note!(log, " next {}", c::ghostty_search_select_next(search));
                        }
                    }
                }
                note_search(&mut log, &terminal, search);
            }
        }
        // Either may go first. The search must then notice that its terminal is gone.
        if random.one_in(2) {
            drop(terminal);
            note!(
                log,
                "\nwithout a terminal {}",
                c::ghostty_search_run(search)
            );
        }
        c::ghostty_search_free(search);
    }
    log
}

/// Write down everything a search can be asked for.
///
/// # Safety
///
/// `search` must be a live search of `terminal`.
unsafe fn note_search(log: &mut String, terminal: &Terminal, search: c::Search) {
    // SAFETY: each result has the type that its key asks for.
    unsafe {
        let get = |key, out| c::ghostty_search_get(search, key, out);
        let (mut status, mut total, mut index) = (-1i32, 0usize, 0usize);
        let result = get(c::SearchData::STATUS, out(&mut status));
        note!(log, " status {result} {status}");
        let mut text = c::String::default();
        let result = get(c::SearchData::NEEDLE, out(&mut text));
        note!(log, " text {result} {}", bytes(&text));
        let result = get(c::SearchData::TOTAL_MATCHES, out(&mut total));
        note!(log, " total {result} {total}");
        let result = get(c::SearchData::SELECTED_INDEX, out(&mut index));
        note!(log, " index {result} {index}");
        let mut selected = c::Selection::default();
        let result = get(c::SearchData::SELECTED_MATCH, out(&mut selected));
        note!(log, " selected {result}");
        if result == 0 {
            note!(log, " {}", terminal.selection(&selected));
        }
        for key in [c::SearchData::MATCHES, c::SearchData::VIEWPORT_MATCHES] {
            // Ask for the count first, then for the matches.
            let mut buffer = c::SelectionBuffer::default();
            let count = get(key, out(&mut buffer));
            let mut matches = vec![c::Selection::default(); buffer.len];
            buffer.ptr = matches.as_mut_ptr();
            buffer.cap = matches.len();
            let result = get(key, out(&mut buffer));
            note!(log, " matches {count} {result}");
            for found in &matches {
                note!(log, " {}", terminal.selection(found));
            }
        }
    }
    note!(log, " scrollbar {}", terminal.scrollbar());
}

/// Click, drag and scroll with every option, set, missing or wrong, while the terminal changes.
pub fn gesture(session: u64) -> String {
    use c::{SelectionGestureEventOption as Set, SelectionGestureEventType as Type};

    const CELL: (u16, u16) = (10, 20);
    let mut random = Random::new(session);
    let mut log = String::new();
    let (cols, rows) = (random.below(12) as u16 + 2, random.below(5) as u16 + 2);
    note!(log, "{cols}x{rows}");
    let terminal = Terminal::new(cols, rows);
    for _ in 0..random.below(30) {
        terminal.write(random.pick(&[
            b"\r\n",
            b"foo ",
            b"ba-r",
            "あ".as_bytes(),
            b"longwordlongword",
            b"   ",
            b"\x1b]133;A\x07$ ",
            b"\x1b]133;B\x07cmd",
            b"\x1b]133;C\x07\r\nout",
            b"\x1b]133;D;0\x07",
            b"a.b/c",
        ]));
    }
    let types = [
        Type::PRESS,
        Type::RELEASE,
        Type::DRAG,
        Type::AUTOSCROLL_TICK,
        Type::DEEP_PRESS,
    ];
    let mut now = 0u64;
    let mut gesture = null_mut();
    // SAFETY: here and below, see the module. Each option has the type that its key asks for.
    unsafe {
        c::ghostty_selection_gesture_new(null(), &mut gesture);
        // Kept between steps, since an event remembers its options.
        let events = types.map(|kind| {
            let mut event = null_mut();
            c::ghostty_selection_gesture_event_new(null(), &mut event, kind);
            event
        });
        for step in 0..25 {
            match random.below(14) {
                0 => terminal.write(b"\r\nmore text"),
                1 => terminal.write(b"\x1b[?1049h"),
                2 => terminal.write(b"\x1b[?1049l"),
                3 => terminal.resize(random.below(12) as u16 + 2, rows),
                _ => {}
            }
            let cols = terminal.cols();
            let kind = random.pick(&[0, 0, 0, 1, 2, 2, 2, 2, 3, 3, 4]);
            now += random.below(400) * 1_000_000;
            let x = random.below(u64::from(cols)) as u16;
            let y = random.below(u64::from(rows)) as u16;
            note!(log, "\n{step}: event {kind} at {x},{y} options");
            let mut set = |option, value| {
                let result = c::ghostty_selection_gesture_event_set(events[kind], option, value);
                note!(log, " {result}");
            };

            let cell = terminal.cell(x, y.into()).filter(|_| !random.one_in(20));
            set(Set::REF, cell.as_ref().map_or(null(), value));
            // Dragging above or below the screen scrolls.
            let edges = [f64::from(y * CELL.1) + 5.0, 0.0, f64::from(rows * CELL.1)];
            let position = c::SurfacePosition {
                x: f64::from(x * CELL.0) + random.below(10) as f64,
                y: if kind == 2 {
                    random.pick(&edges)
                } else {
                    edges[0]
                },
            };
            set(Set::POSITION, value(&position));
            set(Set::REPEAT_DISTANCE, value(&10.0f64));
            let time = (!random.one_in(9)).then_some(now);
            set(Set::TIME_NS, time.as_ref().map_or(null(), value));
            set(Set::REPEAT_INTERVAL_NS, value(&500_000_000u64));
            // Too large for a codepoint now and then.
            let last = if random.one_in(9) { 1 << 21 } else { 46 };
            let boundaries = [32u32, 45, last];
            let codepoints = c::Codepoints {
                ptr: if random.one_in(5) {
                    null()
                } else {
                    boundaries.as_ptr()
                },
                len: random.below(4) as usize,
            };
            let codepoints = (!random.one_in(3)).then_some(codepoints);
            let codepoints = codepoints.as_ref().map_or(null(), value);
            set(Set::WORD_BOUNDARY_CODEPOINTS, codepoints);
            // The first may be one past the last known behavior.
            let behaviors = c::SelectionGestureBehaviors {
                single_click: random.below(5) as i32,
                double_click: random.below(4) as i32,
                triple_click: random.below(4) as i32,
            };
            match random.below(3) {
                0 => set(Set::BEHAVIORS, value(&behaviors)),
                1 => set(Set::BEHAVIORS, null()),
                _ => {}
            }
            set(Set::RECTANGLE, value(&random.one_in(4)));
            let geometry = c::SelectionGestureGeometry {
                columns: cols.into(),
                cell_width: if random.one_in(30) { 0 } else { CELL.0.into() },
                padding_left: random.below(2) as u32 * 3,
                screen_height: (rows * CELL.1).into(),
            };
            set(Set::GEOMETRY, value(&geometry));
            let viewport = c::PointCoordinate { x, y: y.into() };
            set(Set::VIEWPORT, value(&viewport));
            set(11, null());
            set(Set::INVALID, null());

            let mut selection = c::Selection::default();
            let event = events[kind];
            let result =
                c::ghostty_selection_gesture_event(gesture, terminal.0, event, &mut selection);
            note!(log, " selection {result}");
            if result == 0 {
                note!(log, " {}", terminal.selection(&selection));
            }
            use c::SelectionGestureData as Get;
            for key in [
                Get::CLICK_COUNT,
                Get::DRAGGED,
                Get::AUTOSCROLL,
                Get::BEHAVIOR,
            ] {
                // None is larger than this.
                let mut state = 0u32;
                let out = out(&mut state);
                let result = c::ghostty_selection_gesture_get(gesture, terminal.0, key, out);
                note!(log, " {result}={state}");
            }
            let mut anchor = c::GridRef::default();
            let out = out(&mut anchor);
            let result = c::ghostty_selection_gesture_get(gesture, terminal.0, Get::ANCHOR, out);
            note!(log, " anchor {result}");
            if result == 0 {
                note!(log, " {}", terminal.point(&anchor));
            }
            note!(log, " scrollbar {}", terminal.scrollbar());
            if random.one_in(40) {
                c::ghostty_selection_gesture_reset(gesture, terminal.0);
            }
        }
        for event in events {
            c::ghostty_selection_gesture_event_free(event);
        }
        c::ghostty_selection_gesture_free(gesture, terminal.0);
    }
    log
}

/// Parse random SGR parameters, twice.
pub fn sgr(session: u64) -> String {
    use c::SgrAttributeTag as Tag;

    let mut random = Random::new(session);
    let mut log = String::new();
    // The parser takes at most 24, so go beyond that now and then.
    let most = if random.one_in(50) { 40 } else { 9 };
    let count = random.below(most) as usize;
    let mut params = Vec::new();
    let mut separators = Vec::new();
    for _ in 0..count {
        params.push(match random.below(6) {
            0 | 1 => random.below(110) as u16,
            // Colors and underlines, which take more parameters.
            2..=4 => random.pick(&[38, 48, 58, 2, 5, 4]),
            _ => random.below(65_536) as u16,
        });
        separators.push(random.pick(b":;").cast_signed());
    }
    let separators = if random.one_in(3) {
        null()
    } else {
        separators.as_ptr()
    };
    let mut parser = null_mut();
    // SAFETY: see the module. The tag says which value an attribute has.
    unsafe {
        c::ghostty_sgr_new(null(), &mut parser);
        let result = c::ghostty_sgr_set_params(parser, params.as_ptr(), separators, count);
        note!(log, "{params:?} {result}");
        for _ in 0..2 {
            note!(log, "\n");
            let mut attribute = c::SgrAttribute::default();
            while c::ghostty_sgr_next(parser, &mut attribute) {
                let tag = c::ghostty_sgr_attribute_tag(&attribute);
                let value = &*c::ghostty_sgr_attribute_value(&mut attribute);
                note!(log, " {tag}");
                match tag {
                    Tag::UNKNOWN => {
                        let unknown = value.unknown;
                        for get in [c::ghostty_sgr_unknown_full, c::ghostty_sgr_unknown_partial] {
                            let mut start = null();
                            let len = get(unknown, &mut start);
                            // An empty list may have any address.
                            let list = match len {
                                0 => &[],
                                _ => std::slice::from_raw_parts(start, len),
                            };
                            note!(log, "={list:?}");
                        }
                    }
                    Tag::UNDERLINE => note!(log, "={}", value.underline),
                    Tag::UNDERLINE_COLOR | Tag::DIRECT_COLOR_FG | Tag::DIRECT_COLOR_BG => {
                        let color = value.underline_color;
                        note!(log, "={},{},{}", color.r, color.g, color.b);
                    }
                    Tag::UNDERLINE_COLOR_256
                    | Tag::BG_8
                    | Tag::FG_8
                    | Tag::BRIGHT_BG_8
                    | Tag::BRIGHT_FG_8
                    | Tag::BG_256
                    | Tag::FG_256 => note!(log, "={}", value.bg_8),
                    _ => {}
                }
            }
            c::ghostty_sgr_reset(parser);
        }
        c::ghostty_sgr_free(parser);
    }
    log
}

/// Parse OSC commands with a few bytes changed, one after another with the same parser.
pub fn osc(session: u64) -> String {
    const COMMANDS: &[&[u8]] = &[
        b"0;title",
        b"2;t\xff\xfe",
        b"2;",
        b"1;ic",
        b"133;A;aid=1",
        b"133;D;3",
        b"52;c;aGk=",
        b"52;;?",
        b"7;file:///x",
        b"22;pointer",
        b"4;1;?",
        b"10;#fff",
        b"21;foreground=?",
        b"9;note",
        b"777;notify;a;b",
        b"8;id=1;http://x",
        b"8;;",
        b"9;1;100",
        b"9;2;msg",
        b"9;3;tab",
        b"9;4;1;50",
        b"9;5",
        b"9;6;m",
        b"9;7;run",
        b"9;8;ENV",
        b"9;10",
        b"9;11;c",
        b"9;12",
        b"66;s=2;hi",
        b"5522;type=read",
        b"5522",
        b"72;t=a",
        b"3008;start=1",
        b"99;i=1;hi",
        b"9999;what",
        b"7501;state=idle",
        b"7501;?",
        b"1337;Copy=:aGk=",
        b"104",
        b"110",
        b"",
        b"x",
        b"0",
    ];
    const CHANGES: &[u8] = b"0123456789;=?ax\xff";
    let mut random = Random::new(session);
    let mut log = String::new();
    let mut parser = null_mut();
    // SAFETY: see the module. Each result has the type that its key asks for.
    unsafe {
        c::ghostty_osc_new(null(), &mut parser);
        if random.one_in(2) {
            // How much of an unknown command to keep. The others are not options.
            for option in 0..4 {
                let result = c::ghostty_osc_set(parser, option, value(&20usize));
                note!(log, "option {result} ");
            }
        }
        for _ in 0..4 {
            let mut command = random.pick(COMMANDS).to_vec();
            for _ in 0..random.below(3) {
                if command.is_empty() {
                    break;
                }
                let at = random.below(command.len() as u64) as usize;
                match random.below(3) {
                    0 => drop(command.remove(at)),
                    1 => command[at] = random.pick(CHANGES),
                    _ => command.insert(at, random.pick(CHANGES)),
                }
            }
            c::ghostty_osc_reset(parser);
            for &byte in &command {
                c::ghostty_osc_next(parser, byte);
            }
            let terminator = random.pick(b"\x07\x1b\\\x9c");
            let parsed = c::ghostty_osc_end(parser, terminator);
            let kind = c::ghostty_osc_command_type(parsed);
            note!(log, "\n{} {terminator} -> {kind}", command.escape_ascii());
            for key in 0..6 {
                let mut text = c::String::default();
                let result = c::ghostty_osc_command_data(parsed, key, out(&mut text));
                note!(log, " {result}");
                match key {
                    _ if result != 0 => {}
                    // The title and the unknown command are text. The rest are small numbers.
                    0..=2 => note!(log, "={}", bytes(&text)),
                    _ => note!(log, "={}", *(&raw const text).cast::<u8>()),
                }
            }
        }
        c::ghostty_osc_free(parser);
    }
    log
}
