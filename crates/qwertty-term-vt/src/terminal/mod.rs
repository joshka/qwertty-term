//! The terminal state machine. Port of `src/terminal/Terminal.zig`
//! (commit `2da015cd6`).
//!
//! `Terminal` is the protocol/policy layer that sits on top of two [`Screen`]s
//! (primary + alternate, via [`ScreenSet`]) and ties together the landed VT
//! modules: [`modes`](crate::modes), [`charsets`](crate::charsets),
//! [`Tabstops`](crate::tabstops), [`sgr`](crate::sgr), [`csi`](crate::csi),
//! [`color`](crate::color), and the OSC semantic-prompt parser.
//!
//! See `docs/analysis/terminal.md` for the maintainer-grade map. This chunk
//! ports the `Terminal` struct plus its operations wired to the real Screen
//! API. The stream/dispatch layer (`stream.zig`/`stream_terminal.zig`) is the
//! NEXT chunk; method names/signatures here are shaped so it maps 1:1.
//!
//! Seams left for sibling chunks (all marked `TODO(chunk:*)` inline):
//! - kitty graphics exec + storage (`kitty-gfx`)
//! - Glyph Protocol / APC glyph glossary (`apc`)
//! - mouse event/format interpretation (`input`)
//! - the stream handler that drives these methods (`stream`)

mod print;
mod screen_set;

pub use screen_set::{ScreenKey, ScreenSet};

// Re-export so the stream/dispatch layer can name these without reaching
// into `crate::screen`. `ProtectedMode` originates in `screen` (it is a
// Screen-owned enum in the Zig source too).
pub use crate::screen::ProtectedMode;

use crate::charsets::{self, ActiveSlot, Charset, Slots};
use crate::color::{DynamicPalette, DynamicRgb};
use crate::csi::TabClear;
use crate::kitty::storage::{ScrollMargins, ScrollOp};
use crate::modes::{Mode, ModeState};
use crate::page::SemanticPrompt as RowSemanticPrompt;
use crate::page::size::CellCountInt;
use crate::page::style::{self, Style};
use crate::page::{Cell, Page};
use crate::pagelist::Pin;
pub use crate::screen::cursor::CursorStyle;
use crate::screen::semantic::Redraw;
use crate::screen::{Resize, Screen};
use crate::tabstops::Tabstops;

/// Default tab stop interval. Port of `TABSTOP_INTERVAL`.
const TABSTOP_INTERVAL: usize = 8;

/// Whether the terminal is writing to the main display or a status line.
/// Port of `ansi.StatusDisplay`. We don't support a status line, so
/// `StatusLine` prints are black-holed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusDisplay {
    #[default]
    Main,
    StatusLine,
}

/// The scrolling region (incl. left/right margins). Port of
/// `Terminal.ScrollingRegion`. Preconditions: `top < bottom`, `left < right`,
/// `right <= cols - 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollingRegion {
    pub top: CellCountInt,
    pub bottom: CellCountInt,
    pub left: CellCountInt,
    pub right: CellCountInt,
}

/// Modal screen changes (DEC modes 47/1047/1049). Port of
/// `Terminal.SwitchScreenMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchScreenMode {
    /// Legacy (mode 47): switch + copy cursor, no clear.
    M47,
    /// Mode 1047: clear the alternate screen on exit; copy cursor.
    M1047,
    /// Mode 1049: save cursor + clear alt on entry, restore on exit.
    M1049,
}

/// Options for scrolling the viewport of the terminal grid. Port of
/// `Terminal.ScrollViewport`.
#[derive(Debug, Clone, Copy)]
pub enum ScrollViewport {
    /// Scroll to the top of the scrollback.
    Top,
    /// Scroll to the bottom (top of the active area).
    Bottom,
    /// Scroll by a delta; up is negative.
    Delta(isize),
    /// Scroll to an absolute row offset from the top of the scrollable area.
    Row(usize),
}

/// The dynamic color configuration. Port of `Terminal.Colors`.
#[derive(Debug, Clone)]
pub struct Colors {
    pub background: DynamicRgb,
    pub foreground: DynamicRgb,
    pub cursor: DynamicRgb,
    pub palette: DynamicPalette,
}

impl Default for Colors {
    /// Port of `Colors.default`.
    fn default() -> Self {
        Colors {
            background: DynamicRgb::UNSET,
            foreground: DynamicRgb::UNSET,
            cursor: DynamicRgb::UNSET,
            palette: DynamicPalette::DEFAULT,
        }
    }
}

/// Terminal-level renderer dirty flags. Port of `Terminal.Dirty`. Distinct
/// from `Screen::Dirty`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dirty {
    pub palette: bool,
    pub reverse_colors: bool,
    pub clear: bool,
    pub preedit: bool,
    pub glyph_glossary: bool,
}

/// The XTSHIFTESCAPE tri-state. Port of the inline `mouse_shift_capture` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseShiftCapture {
    #[default]
    Null,
    False,
    True,
}

/// The mouse-tracking event mode. Mutually exclusive; set by DEC modes
/// 9/1000/1002/1003. Port of `mouse.Event`. The input layer reads this to
/// decide whether (and which) mouse events to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseEvent {
    #[default]
    None,
    /// Mode 9: X10 compatibility (press only).
    X10,
    /// Mode 1000: normal (press + release).
    Normal,
    /// Mode 1002: button-event (press/release + motion while pressed).
    Button,
    /// Mode 1003: any-event (all motion).
    Any,
}

impl MouseEvent {
    /// True if this mode reports motion events. Port of `mouse.eventSendsMotion`.
    pub fn sends_motion(self) -> bool {
        matches!(self, MouseEvent::Button | MouseEvent::Any)
    }
}

/// The mouse-report wire format. Mutually exclusive; set by DEC modes
/// 1005/1006/1015/1016. Port of `mouse.Format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseFormat {
    #[default]
    X10,
    /// Mode 1005: UTF-8.
    Utf8,
    /// Mode 1006: SGR.
    Sgr,
    /// Mode 1015: urxvt.
    Urxvt,
    /// Mode 1016: SGR-pixels.
    SgrPixels,
}

/// The mouse cursor shape, set via OSC 22. The variants are the W3C/CSS
/// cursor shapes so the set is cross-platform (the apprt maps them to native
/// cursors). Default is [`MouseShape::Text`]. Port of `mouse.Shape`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseShape {
    Default,
    ContextMenu,
    Help,
    Pointer,
    Progress,
    Wait,
    Cell,
    Crosshair,
    #[default]
    Text,
    VerticalText,
    Alias,
    Copy,
    Move,
    NoDrop,
    NotAllowed,
    Grab,
    Grabbing,
    AllScroll,
    ColResize,
    RowResize,
    NResize,
    EResize,
    SResize,
    WResize,
    NeResize,
    NwResize,
    SeResize,
    SwResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ZoomIn,
    ZoomOut,
}

impl MouseShape {
    /// Parse an OSC 22 shape name. Accepts the CSS names plus the X11/legacy
    /// aliases upstream recognizes. Port of `mouse.Shape.fromString` +
    /// `string_map`. Returns `None` for an unknown name.
    pub fn from_name(v: &str) -> Option<MouseShape> {
        use MouseShape as S;
        Some(match v {
            "default" | "left_ptr" => S::Default,
            "context-menu" => S::ContextMenu,
            "help" | "question_arrow" => S::Help,
            "pointer" | "hand" => S::Pointer,
            "progress" | "left_ptr_watch" => S::Progress,
            "wait" | "watch" => S::Wait,
            "cell" => S::Cell,
            "crosshair" | "cross" => S::Crosshair,
            "text" | "xterm" => S::Text,
            "vertical-text" => S::VerticalText,
            "alias" | "dnd-link" => S::Alias,
            "copy" | "dnd-copy" => S::Copy,
            "move" | "dnd-move" => S::Move,
            "no-drop" | "dnd-no-drop" => S::NoDrop,
            "not-allowed" | "crossed_circle" => S::NotAllowed,
            "grab" | "hand1" => S::Grab,
            "grabbing" => S::Grabbing,
            "all-scroll" | "fleur" => S::AllScroll,
            "col-resize" => S::ColResize,
            "row-resize" => S::RowResize,
            "n-resize" | "top_side" => S::NResize,
            "e-resize" | "right_side" => S::EResize,
            "s-resize" | "bottom_side" => S::SResize,
            "w-resize" | "left_side" => S::WResize,
            "ne-resize" | "top_right_corner" => S::NeResize,
            "nw-resize" | "top_left_corner" => S::NwResize,
            "se-resize" | "bottom_right_corner" => S::SeResize,
            "sw-resize" | "bottom_left_corner" => S::SwResize,
            "ew-resize" => S::EwResize,
            "ns-resize" => S::NsResize,
            "nesw-resize" => S::NeswResize,
            "nwse-resize" => S::NwseResize,
            "zoom-in" => S::ZoomIn,
            "zoom-out" => S::ZoomOut,
            _ => return None,
        })
    }
}

/// Packed terminal flags. Port of `Terminal.flags`.
#[derive(Debug, Clone, Copy)]
pub struct Flags {
    /// Kitty extension: OSC 133 `redraw=0` disables prompt clear on resize.
    pub shell_redraws_prompt: Redraw,
    /// Set via ESC[4;2m (XTMODKEYS); any other modify-key mode clears it.
    pub modify_other_keys_2: bool,
    pub mouse_shift_capture: MouseShiftCapture,
    /// The active mouse-tracking mode (DEC 9/1000/1002/1003). State only; the
    /// input layer encodes the actual reports.
    pub mouse_event: MouseEvent,
    /// The active mouse-report format (DEC 1005/1006/1015/1016).
    pub mouse_format: MouseFormat,
    pub focused: bool,
    /// The checksum variant DECRQCRA computes (XTCHECKSUM), as the packed bits
    /// of `xt_checksum.Flags`: positive 1, no attributes 2, no trim 4,
    /// undrawn 8, full 16.
    pub xt_checksum: u8,
    /// True if the terminal view may be visible. Unknown visibility is
    /// represented as visible so callers behave conservatively.
    pub visible: bool,
    /// Whether a resize may pull rows out of scrollback back into the active
    /// area. This is configuration based on the pty, so a reset keeps it.
    pub resize_pull_scrollback: bool,
    pub password_input: bool,
    pub selection_scroll: bool,
    pub search_viewport_dirty: bool,
    pub dirty: Dirty,
}

impl Default for Flags {
    fn default() -> Self {
        Flags {
            shell_redraws_prompt: Redraw::True,
            modify_other_keys_2: false,
            mouse_shift_capture: MouseShiftCapture::Null,
            mouse_event: MouseEvent::None,
            mouse_format: MouseFormat::X10,
            focused: true,
            xt_checksum: 0,
            visible: true,
            resize_pull_scrollback: true,
            password_input: false,
            selection_scroll: false,
            search_viewport_dirty: false,
            dirty: Dirty::default(),
        }
    }
}

/// Options for constructing a [`Terminal`]. Port of `Terminal.Options`
/// (kitty-image / glyph options are seams for later chunks).
#[derive(Debug, Clone)]
pub struct Options {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
    pub max_scrollback: usize,
    pub colors: Colors,
    /// The cursor shape restored by `CSI 0 SP q`, RIS and DECSTR.
    pub default_cursor_style: CursorStyle,
    /// The cursor blink behavior restored with the shape. `None` is the
    /// emulator default, which blinks.
    pub default_cursor_blink: Option<bool>,
    /// The DECRQCRA checksum variant restored by RIS and DECSTR.
    pub default_xt_checksum: u8,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            cols: 80,
            rows: 24,
            max_scrollback: 10_000,
            colors: Colors::default(),
            default_cursor_style: CursorStyle::Block,
            default_cursor_blink: Some(false),
            default_xt_checksum: 0,
        }
    }
}

/// Terminal-level cursor state: the configured defaults, and whether the
/// cursor currently follows them. Port of `Terminal.Cursor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorDefaults {
    /// True if the cursor follows the defaults below.
    pub is_default: bool,
    /// The shape selected by a reset or `CSI 0 SP q`.
    pub default_style: CursorStyle,
    /// The blink behavior selected by a reset or `CSI 0 SP q`. `None` is the
    /// emulator default, which blinks.
    pub default_blink: Option<bool>,
}

/// The size of one cell in pixels, scaled for the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
}

/// A terminal resize in cells, with optional pixel geometry. Port of
/// `Terminal.Resize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalResize {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
    /// `None` leaves the pixel size as it was.
    pub cell_size_px: Option<CellSize>,
}

/// Why [`Terminal::resize_with`] failed. Port of `Terminal.ResizeError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeError {
    /// A dimension was zero.
    InvalidValue,
}

impl std::fmt::Display for ResizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResizeError::InvalidValue => f.write_str("terminal dimensions must not be zero"),
        }
    }
}

impl std::error::Error for ResizeError {}

/// The terminal state machine. Port of `Terminal`.
pub struct Terminal {
    /// The set of screens (primary + lazy alternate).
    pub screens: ScreenSet,

    /// Whether we're writing to the main display or a status line.
    pub status_display: StatusDisplay,

    /// The tab stops.
    pub tabstops: Tabstops,

    /// The grid size.
    pub rows: CellCountInt,
    pub cols: CellCountInt,

    /// The screen size in pixels (pty/image events).
    pub width_px: u32,
    pub height_px: u32,

    /// The current scrolling region.
    pub scrolling_region: ScrollingRegion,

    /// The last reported OSC 7 pwd.
    pub pwd: Vec<u8>,

    /// The OSC 0/2 window title.
    pub title: Vec<u8>,

    /// The dynamic color state.
    pub colors: Colors,

    /// The previous printed char (for REP `ESC [ n b`).
    pub previous_char: Option<u32>,

    /// The active modes.
    pub modes: ModeState,

    /// Packed terminal flags.
    pub flags: Flags,

    /// The configured cursor defaults.
    pub cursor: CursorDefaults,

    /// The checksum variant restored by RIS and DECSTR. The current variant is
    /// `flags.xt_checksum`.
    pub default_xt_checksum: u8,

    /// The mouse cursor shape requested via OSC 22. Default [`MouseShape::Text`];
    /// the apprt reads this and applies the native cursor.
    pub mouse_shape: MouseShape,
}

impl Terminal {
    /// Initialize a new terminal.
    ///
    /// # Panics
    ///
    /// Panics if either dimension is zero. Use [`try_new`](Self::try_new) for a
    /// size from an untrusted source.
    pub fn new(opts: Options) -> Terminal {
        Self::try_new(opts).expect("terminal dimensions must not be zero")
    }

    /// Initialize a new terminal. Port of `init`.
    ///
    /// # Errors
    ///
    /// Returns [`ResizeError::InvalidValue`] if either dimension is zero.
    pub fn try_new(opts: Options) -> Result<Terminal, ResizeError> {
        let cols = opts.cols;
        let rows = opts.rows;
        if cols == 0 || rows == 0 {
            return Err(ResizeError::InvalidValue);
        }

        let screens = ScreenSet::new(crate::screen::Options {
            cols,
            rows,
            max_scrollback: opts.max_scrollback,
        });

        let mut terminal = Terminal {
            screens,
            status_display: StatusDisplay::Main,
            tabstops: Tabstops::new(cols as usize, TABSTOP_INTERVAL),
            rows,
            cols,
            width_px: 0,
            height_px: 0,
            scrolling_region: ScrollingRegion {
                top: 0,
                bottom: rows - 1,
                left: 0,
                right: cols - 1,
            },
            pwd: Vec::new(),
            title: Vec::new(),
            colors: opts.colors,
            previous_char: None,
            modes: ModeState::new(),
            flags: Flags::default(),
            cursor: CursorDefaults {
                is_default: true,
                default_style: opts.default_cursor_style,
                default_blink: opts.default_cursor_blink,
            },
            default_xt_checksum: 0,
            mouse_shape: MouseShape::Text,
        };
        terminal.set_default_xt_checksum(opts.default_xt_checksum);
        terminal.set_cursor_style(crate::stream::CursorStyle::Default);
        Ok(terminal)
    }

    /// The active screen. Port of `self.screens.active`.
    #[inline]
    pub fn screen(&self) -> &Screen {
        self.screens.active()
    }

    /// The active screen (mutable).
    #[inline]
    pub fn screen_mut(&mut self) -> &mut Screen {
        self.screens.active_mut()
    }

    // ---- configured defaults --------------------------------------------

    /// Set the checksum variant restored by RIS and DECSTR. This also changes
    /// the current variant. Port of `setDefaultXtChecksum`.
    pub fn set_default_xt_checksum(&mut self, flags: u8) {
        self.default_xt_checksum = flags;
        self.flags.xt_checksum = flags;
    }

    /// Change the cursor's current shape and blink behavior (DECSCUSR). Port of
    /// `setCursorStyle`.
    pub fn set_cursor_style(&mut self, value: crate::stream::CursorStyle) {
        use crate::stream::CursorStyle as Request;

        // An explicit appearance stays until the program selects the default
        // again, even if the configured defaults change.
        self.cursor.is_default = value == Request::Default;

        let blink = match value {
            Request::Default => self.cursor.default_blink.unwrap_or(true),
            Request::SteadyBlock | Request::SteadyBar | Request::SteadyUnderline => false,
            Request::BlinkingBlock | Request::BlinkingBar | Request::BlinkingUnderline => true,
        };
        let shape = match value {
            Request::Default => self.cursor.default_style,
            Request::BlinkingBlock | Request::SteadyBlock => CursorStyle::Block,
            Request::BlinkingBar | Request::SteadyBar => CursorStyle::Bar,
            Request::BlinkingUnderline | Request::SteadyUnderline => CursorStyle::Underline,
        };
        self.modes.set(Mode::CursorBlinking, blink);
        self.screen_mut().cursor.cursor_style = shape;
    }

    /// Change the default cursor shape. It applies now if the cursor follows its
    /// defaults, and otherwise at the next reset or `CSI 0 SP q`. Port of
    /// `setDefaultCursorStyle`.
    pub fn set_default_cursor_style(&mut self, style: CursorStyle) {
        self.cursor.default_style = style;
        if self.cursor.is_default {
            self.set_cursor_style(crate::stream::CursorStyle::Default);
        }
    }

    /// Change the default cursor blink behavior, where `None` is the emulator
    /// default (blinking). It applies when the shape in
    /// [`set_default_cursor_style`](Self::set_default_cursor_style) would. Port
    /// of `setDefaultCursorBlink`.
    pub fn set_default_cursor_blink(&mut self, blink: Option<bool>) {
        self.cursor.default_blink = blink;
        if self.cursor.is_default {
            self.set_cursor_style(crate::stream::CursorStyle::Default);
        }
    }

    // ---- charset -------------------------------------------------------

    /// Set the charset into the given slot. Port of `configureCharset`.
    pub fn configure_charset(&mut self, slot: Slots, set: Charset) {
        self.screen_mut().charset.charsets.set(slot, set);
    }

    /// Invoke the charset in `slot` into the active slot. If `single`, it is
    /// only invoked for a single char. Port of `invokeCharset`.
    pub fn invoke_charset(&mut self, active: ActiveSlot, slot: Slots, single: bool) {
        if single {
            debug_assert_eq!(active, ActiveSlot::Gl);
            self.screen_mut().charset.single_shift = Some(slot);
            return;
        }
        match active {
            ActiveSlot::Gl => self.screen_mut().charset.gl = slot,
            ActiveSlot::Gr => self.screen_mut().charset.gr = slot,
        }
    }

    // ---- simple motion -------------------------------------------------

    /// Carriage return: move the cursor to the first column. Port of
    /// `carriageReturn`.
    pub fn carriage_return(&mut self) {
        self.screen_mut().cursor.pending_wrap = false;

        let origin = self.modes.get(Mode::Origin);
        let region_left = self.scrolling_region.left;
        let cursor_x = self.screen().cursor.x;
        // Structure kept 1:1 with Zig `carriageReturn`: origin mode OR cursor at
        // or past the left margin both go to the left margin; otherwise col 0.
        #[allow(clippy::if_same_then_else)]
        let target = if origin {
            region_left
        } else if cursor_x >= region_left {
            region_left
        } else {
            0
        };
        self.screen_mut().cursor_horizontal_absolute(target);
    }

    /// Linefeed: move the cursor to the next line. Port of `linefeed`.
    pub fn linefeed(&mut self) {
        self.index();
        if self.modes.get(Mode::Linefeed) {
            self.carriage_return();
        }
    }

    /// Backspace: move the cursor back one column. Port of `backspace`.
    pub fn backspace(&mut self) {
        self.cursor_left(1);
    }

    // ---- cursor moves with clamping ------------------------------------

    /// Move the cursor up, clamped to the scroll region. Port of `cursorUp`.
    pub fn cursor_up(&mut self, count_req: usize) {
        self.screen_mut().cursor.pending_wrap = false;

        let y = self.screen().cursor.y;
        let top = self.scrolling_region.top;
        let max = if y >= top { y - top } else { y };
        let count = count_req.max(1).min(max as usize) as CellCountInt;
        self.screen_mut().cursor_up(count);
    }

    /// Move the cursor down, clamped to the scroll region. Port of `cursorDown`.
    pub fn cursor_down(&mut self, count_req: usize) {
        self.screen_mut().cursor.pending_wrap = false;

        let y = self.screen().cursor.y;
        let bottom = self.scrolling_region.bottom;
        let max = if y <= bottom {
            bottom - y
        } else {
            self.rows - y - 1
        };
        let count = count_req.max(1).min(max as usize) as CellCountInt;
        self.screen_mut().cursor_down(count);
    }

    /// Move the cursor right, clamped to the scroll region. Port of `cursorRight`.
    pub fn cursor_right(&mut self, count_req: usize) {
        self.screen_mut().cursor.pending_wrap = false;

        let x = self.screen().cursor.x;
        let right = self.scrolling_region.right;
        let max = if x <= right {
            right - x
        } else {
            self.cols - x - 1
        };
        let count = count_req.max(1).min(max as usize) as CellCountInt;
        self.screen_mut().cursor_right(count);
    }

    /// Move the cursor left, honoring the reverse-wrap / XTREVWRAP(2) modes.
    /// Port of `cursorLeft` — the trickiest motion op.
    pub fn cursor_left(&mut self, count_req: usize) {
        #[derive(PartialEq, Eq)]
        enum WrapMode {
            None,
            Reverse,
            ReverseExtended,
        }

        let wrap_mode = if !self.modes.get(Mode::Wraparound) {
            WrapMode::None
        } else if self.modes.get(Mode::ReverseWrapExtended) {
            WrapMode::ReverseExtended
        } else if self.modes.get(Mode::ReverseWrap) {
            WrapMode::Reverse
        } else {
            WrapMode::None
        };

        let mut count = count_req.max(1);

        // Fast/typical path: no wrap. Like `cursor_right`, this stops at the left
        // margin unless the cursor is already left of it.
        if wrap_mode == WrapMode::None {
            let x = self.screen().cursor.x;
            let left_margin = if x < self.scrolling_region.left {
                0
            } else {
                self.scrolling_region.left
            };
            let amount = count.min((x - left_margin) as usize) as CellCountInt;
            self.screen_mut().cursor_left(amount);
            self.screen_mut().cursor.pending_wrap = false;
            return;
        }

        // Pending-wrap in reverse mode decrements the move by one (xterm).
        if self.screen().cursor.pending_wrap {
            count -= 1;
            self.screen_mut().cursor.pending_wrap = false;
            if count == 0 {
                return;
            }
        }

        let top = self.scrolling_region.top;
        let bottom = self.scrolling_region.bottom;
        let right_margin = self.scrolling_region.right;
        let left_margin = if self.screen().cursor.x < self.scrolling_region.left {
            0
        } else {
            self.scrolling_region.left
        };

        // Edge case: already at the left margin.
        if self.screen().cursor.x == left_margin {
            match wrap_mode {
                WrapMode::Reverse => {
                    if self.screen().cursor.y <= top {
                        self.screen_mut().cursor_absolute(left_margin, top);
                        return;
                    }
                }
                WrapMode::ReverseExtended => {}
                WrapMode::None => unreachable!(),
            }
        }

        loop {
            // We can move at most to the left margin.
            let max = self.screen().cursor.x - left_margin;
            let amount = count.min(max as usize);
            count -= amount;
            self.screen_mut().cursor_left(amount as CellCountInt);

            if count == 0 {
                break;
            }

            // At the top of the region.
            if self.screen().cursor.y == top {
                if wrap_mode != WrapMode::ReverseExtended {
                    break;
                }
                self.screen_mut().cursor_absolute(right_margin, bottom);
                count -= 1;
                continue;
            }

            // Undefined-in-xterm guard: wrap up to (0,0) and stop.
            if self.screen().cursor.y == 0 {
                debug_assert_eq!(self.screen().cursor.x, left_margin);
                break;
            }

            // If the previous line isn't wrapped, we're done.
            if wrap_mode != WrapMode::ReverseExtended {
                // SAFETY: cursor.y > 0 here, so a row exists 1 above.
                let prev_row = unsafe { self.screen().cursor_row_up(1) };
                let wrapped = unsafe { (*prev_row).wrap() };
                if !wrapped {
                    break;
                }
            }

            let new_y = self.screen().cursor.y - 1;
            self.screen_mut().cursor_absolute(right_margin, new_y);
            count -= 1;
        }
    }

    // ---- save / restore cursor -----------------------------------------

    /// Save cursor position and state (DECSC). Port of `saveCursor`.
    pub fn save_cursor(&mut self) {
        let origin = self.modes.get(Mode::Origin);
        let screen = self.screen_mut();
        screen.saved_cursor = Some(crate::screen::cursor::SavedCursor {
            x: screen.cursor.x,
            y: screen.cursor.y,
            style: screen.cursor.style,
            protected: screen.cursor.protected,
            pending_wrap: screen.cursor.pending_wrap,
            origin,
            charset: screen.charset,
        });
    }

    /// Restore cursor position and state (DECRC). Port of `restoreCursor`.
    pub fn restore_cursor(&mut self) {
        let cols = self.cols;
        let rows = self.rows;
        let saved =
            self.screen()
                .saved_cursor
                .clone()
                .unwrap_or(crate::screen::cursor::SavedCursor {
                    x: 0,
                    y: 0,
                    style: Style::default(),
                    protected: false,
                    pending_wrap: false,
                    origin: false,
                    charset: charsets::CharsetState::default(),
                });

        // Set the style first because it can fail.
        self.screen_mut().cursor.style = saved.style;
        if self.screen_mut().manual_style_update().is_err() {
            // Revert to an unstyled cursor; the restore must otherwise succeed.
            self.screen_mut().cursor.style = Style::default();
            self.screen_mut()
                .manual_style_update()
                .expect("default-style update cannot fail");
        }

        self.screen_mut().charset = saved.charset;
        self.modes.set(Mode::Origin, saved.origin);
        self.screen_mut().cursor.pending_wrap = saved.pending_wrap;
        self.screen_mut().cursor.protected = saved.protected;
        let x = saved.x.min(cols - 1);
        let y = saved.y.min(rows - 1);
        self.screen_mut().cursor_absolute(x, y);
        self.screen().assert_integrity();
    }

    // ---- protected mode ------------------------------------------------

    /// Set the character protection mode. Port of `setProtectedMode`.
    pub fn set_protected_mode(&mut self, mode: ProtectedMode) {
        match mode {
            ProtectedMode::Off => {
                // screen.protected_mode is NEVER reset to Off — eraseChars
                // depends on knowing the most recent mode.
                self.screen_mut().cursor.protected = false;
            }
            ProtectedMode::Iso => {
                self.screen_mut().cursor.protected = true;
                self.screen_mut().protected_mode = ProtectedMode::Iso;
            }
            ProtectedMode::Dec => {
                self.screen_mut().cursor.protected = true;
                self.screen_mut().protected_mode = ProtectedMode::Dec;
            }
        }
    }

    // ---- tabs ----------------------------------------------------------

    /// Horizontal tab: move to the next tabstop. Port of `horizontalTab`.
    pub fn horizontal_tab(&mut self) {
        while self.screen().cursor.x < self.scrolling_region.right {
            self.screen_mut().cursor_right(1);
            if self.tabstops.get(self.screen().cursor.x as usize) {
                return;
            }
        }
    }

    /// Move to the previous tabstop. Port of `horizontalTabBack`.
    pub fn horizontal_tab_back(&mut self) {
        let left_limit = if self.modes.get(Mode::Origin) {
            self.scrolling_region.left
        } else {
            0
        };
        loop {
            if self.screen().cursor.x <= left_limit {
                return;
            }
            self.screen_mut().cursor_left(1);
            if self.tabstops.get(self.screen().cursor.x as usize) {
                return;
            }
        }
    }

    /// Clear tab stops. Port of `tabClear`.
    pub fn tab_clear(&mut self, cmd: TabClear) {
        match cmd {
            TabClear::Current => {
                let x = self.screen().cursor.x as usize;
                self.tabstops.unset(x);
            }
            TabClear::All => self.tabstops.reset(0),
            _ => {}
        }
    }

    /// Set a tab stop at the cursor. Port of `tabSet`.
    pub fn tab_set(&mut self) {
        let x = self.screen().cursor.x as usize;
        self.tabstops.set(x);
    }

    /// Reset tab stops to the default interval. Port of `tabReset`.
    pub fn tab_reset(&mut self) {
        self.tabstops.reset(TABSTOP_INTERVAL);
    }

    // ---- index family --------------------------------------------------

    /// IND / LF: move to the next line in the scroll region, possibly scrolling.
    /// Port of `index`.
    ///
    /// PROGRESS: the scrollback fast path (`cursorScrollAbove`) and the l/r-margin
    /// slow path (`scrollUp` with bg fill) are NOT yet wired — see PROGRESS note
    /// in `docs/analysis/terminal.md`. This implements the no-scroll moves and
    /// the full-screen `erase_row_bounded` hot path.
    pub fn index(&mut self) {
        // Unset pending wrap.
        self.screen_mut().cursor.pending_wrap = false;

        // Semantic-content propagation after any scroll.
        let apply_semantic = |t: &mut Terminal| {
            let clear_eol = t.screen().cursor.semantic_content_clear_eol;
            if t.screen().cursor.semantic_content != crate::page::SemanticContent::Output {
                if clear_eol {
                    t.screen_mut().cursor.semantic_content = crate::page::SemanticContent::Output;
                    t.screen_mut().cursor.semantic_content_clear_eol = false;
                } else {
                    // SAFETY: cursor row live.
                    unsafe {
                        (*t.screen().cursor.page_row)
                            .set_semantic_prompt(RowSemanticPrompt::PromptContinuation);
                    }
                }
            }
        };

        let y = self.screen().cursor.y;
        let top = self.scrolling_region.top;
        let bottom = self.scrolling_region.bottom;

        // Outside the scroll region: move down one (if room).
        if y < top || y > bottom {
            if y < self.rows - 1 {
                self.screen_mut().cursor_down(1);
            }
            apply_semantic(self);
            return;
        }

        let x = self.screen().cursor.x;
        // Inside the region and on the bottom-most line: scroll up.
        if y == bottom && x >= self.scrolling_region.left && x <= self.scrolling_region.right {
            // Scrolling moves the rows that placements are pinned to.
            self.screen_mut().kitty_images.mark_dirty();

            // If the scrolling region is at the top, we create scrollback — but
            // only if the screen retains scrollback. If it doesn't (the alt
            // screen, or any no-scrollback screen), creating scrollback is pure
            // overhead: those rows are never visible and are pruned later (each
            // scroll paying PageList.grow() + amortized page pruning, incl. a
            // 512 KB memset per recycled page). In that case use the in-place
            // region scroll below, unless the region is a single row
            // (bottom == 0), which cursor_scroll_region_up can't handle
            // (cursor_scroll_above special-cases it). Port of upstream
            // index()'s no_scrollback gate (77190bd02, change 1).
            if self.scrolling_region.top == 0
                && self.scrolling_region.left == 0
                && self.scrolling_region.right == self.cols - 1
                && (!self.screen().no_scrollback || self.scrolling_region.bottom == 0)
            {
                if self.screen().kitty_images.placements.is_empty() {
                    self.screen_mut().cursor_scroll_above();
                } else {
                    self.index_scroll_with_images(ScrollOp::WindowShift);
                }
                apply_semantic(self);
                return;
            }

            // Slow path for left/right scrolling region margins.
            if self.scrolling_region.left != 0 || self.scrolling_region.right != self.cols - 1 {
                self.scroll_up(1);
                apply_semantic(self);
                return;
            }

            // Otherwise (a full-width region that is either top != 0 or on a
            // no-scrollback screen) use the fast in-place region scroll. It
            // discards the region's top row (no scrollback), shifts the rest up,
            // and fills the cursor row with the blank — handling both a zero
            // blank and an SGR-bg blank. Port of upstream's cursorScrollRegionUp
            // routing (77190bd02), which replaced the erase_row_bounded +
            // Point->Pin resolution + cursor re-resolution + manual_style_update
            // the old path paid.
            if self.screen().kitty_images.placements.is_empty() {
                let limit = (bottom - self.scrolling_region.top) as usize;
                self.screen_mut().cursor_scroll_region_up(limit);
            } else {
                self.index_scroll_with_images(ScrollOp::InPlace);
            }
            apply_semantic(self);
            return;
        }

        // Inside the region, not bottom: move down one (max to region bottom).
        if y < bottom {
            self.screen_mut().cursor_down(1);
        }
        apply_semantic(self);
    }

    /// The scroll in `index` when there are image placements to adjust, kept out
    /// of line so that the usual path pays only for the check. Port of
    /// `indexScrollWithImages`.
    #[cold]
    #[inline(never)]
    fn index_scroll_with_images(&mut self, op: ScrollOp) {
        let state = ScrollMargins::begin(self, -1, op);
        match op {
            ScrollOp::WindowShift => self.screen_mut().cursor_scroll_above(),
            ScrollOp::InPlace => {
                let limit = (self.scrolling_region.bottom - self.scrolling_region.top) as usize;
                self.screen_mut().cursor_scroll_region_up(limit);
            }
        }
        if let Some(state) = state {
            state.end(self);
        }
    }

    /// Begin adjusting image placements for a scroll of the region by `count`
    /// rows, up if `up`. `begin` does nothing without placements or margins.
    fn scroll_images_begin(
        &mut self,
        count: usize,
        up: bool,
        op: ScrollOp,
    ) -> Option<ScrollMargins> {
        let height = (self.scrolling_region.bottom - self.scrolling_region.top) as usize + 1;
        let delta = count.min(height) as isize;
        ScrollMargins::begin(self, if up { -delta } else { delta }, op)
    }

    /// RI: move to the previous line, possibly scrolling down. Port of
    /// `reverseIndex`.
    pub fn reverse_index(&mut self) {
        let cursor = &self.screen().cursor;
        if cursor.y != self.scrolling_region.top
            || cursor.x < self.scrolling_region.left
            || cursor.x > self.scrolling_region.right
        {
            self.cursor_up(1);
            return;
        }
        self.scroll_down(1);
    }

    // ---- cursor position / margins -------------------------------------

    /// Set cursor position (CUP), 1-indexed, origin/margin-aware. Port of
    /// `setCursorPos`.
    pub fn set_cursor_pos(&mut self, row_req: usize, col_req: usize) {
        let (x_offset, y_offset, x_max, y_max) = if self.modes.get(Mode::Origin) {
            (
                self.scrolling_region.left,
                self.scrolling_region.top,
                self.scrolling_region.right + 1,
                self.scrolling_region.bottom + 1,
            )
        } else {
            (0, 0, self.cols, self.rows)
        };

        self.screen_mut().cursor.pending_wrap = false;

        let row = if row_req == 0 { 1 } else { row_req };
        let col = if col_req == 0 { 1 } else { col_req };
        // Clamp in `usize` BEFORE narrowing to `CellCountInt`: upstream computes
        // `@min(max, req + offset) -| 1` in the wide request type, so a request
        // past the grid (e.g. VPR/CUP with a param ≥ 65536) clamps to the edge.
        // Casting `req` to `CellCountInt` first would truncate (65536 → 0) and
        // wrongly move to the top/left. The result is ≤ `*_max`, so the final
        // narrowing is lossless. (Found via the ghostty AFL corpus replay.)
        let x = (x_max as usize)
            .min(col.saturating_add(x_offset as usize))
            .saturating_sub(1) as CellCountInt;
        let y = (y_max as usize)
            .min(row.saturating_add(y_offset as usize))
            .saturating_sub(1) as CellCountInt;

        let cur_x = self.screen().cursor.x;
        let cur_y = self.screen().cursor.y;
        if y == cur_y {
            if x > cur_x {
                self.screen_mut().cursor_right(x - cur_x);
            } else {
                self.screen_mut().cursor_left(cur_x - x);
            }
            return;
        }
        self.screen_mut().cursor_absolute(x, y);
    }

    /// The cursor position in the coordinates [`set_cursor_pos`] takes:
    /// 1-indexed, and relative to the scrolling region in origin mode. Port of
    /// `cursorPosForSet`.
    ///
    /// [`set_cursor_pos`]: Self::set_cursor_pos
    fn cursor_pos_for_set(&self) -> (usize, usize) {
        let cursor = &self.screen().cursor;
        let (top, left) = if self.modes.get(Mode::Origin) {
            (self.scrolling_region.top, self.scrolling_region.left)
        } else {
            (0, 0)
        };
        (
            cursor.y.saturating_sub(top) as usize + 1,
            cursor.x.saturating_sub(left) as usize + 1,
        )
    }

    /// VPA: move to a row (1-indexed), keeping the column. In origin mode the
    /// row is relative to the top margin. Port of `setCursorRow`.
    pub fn set_cursor_row(&mut self, row: usize) {
        let (_, col) = self.cursor_pos_for_set();
        self.set_cursor_pos(row, col);
    }

    /// CHA and HPA: move to a column (1-indexed), keeping the row. In origin
    /// mode the column is relative to the left margin. Port of `setCursorCol`.
    pub fn set_cursor_col(&mut self, col: usize) {
        let (row, _) = self.cursor_pos_for_set();
        self.set_cursor_pos(row, col);
    }

    /// VPR: move down by `count` rows, keeping the column. Unlike
    /// [`cursor_down`](Self::cursor_down), this stops only at the bottom of the
    /// screen, or of the scrolling region in origin mode. Port of
    /// `cursorRowRelative`.
    pub fn cursor_row_relative(&mut self, count: usize) {
        let (row, col) = self.cursor_pos_for_set();
        self.set_cursor_pos(row.saturating_add(count), col);
    }

    /// HPR: move right by `count` columns, keeping the row. Unlike
    /// [`cursor_right`](Self::cursor_right), this stops only at the right edge
    /// of the screen, or of the scrolling region in origin mode. Port of
    /// `cursorColRelative`.
    pub fn cursor_col_relative(&mut self, count: usize) {
        let (row, col) = self.cursor_pos_for_set();
        self.set_cursor_pos(row, col.saturating_add(count));
    }

    /// DECSTBM: set the top/bottom margins (1-indexed). Port of
    /// `setTopAndBottomMargin`.
    pub fn set_top_and_bottom_margin(&mut self, top_req: usize, bottom_req: usize) {
        let top = top_req.max(1);
        let bottom = if bottom_req == 0 {
            self.rows as usize
        } else {
            bottom_req
        }
        .min(self.rows as usize);
        if top >= bottom {
            return;
        }
        self.scrolling_region.top = (top - 1) as CellCountInt;
        self.scrolling_region.bottom = (bottom - 1) as CellCountInt;
        self.set_cursor_pos(1, 1);
    }

    /// DECSLRM: set the left/right margins (1-indexed). Port of
    /// `setLeftAndRightMargin`.
    pub fn set_left_and_right_margin(&mut self, left_req: usize, right_req: usize) {
        if !self.modes.get(Mode::EnableLeftAndRightMargin) {
            return;
        }
        let left = left_req.max(1);
        let right = if right_req == 0 {
            self.cols as usize
        } else {
            right_req
        }
        .min(self.cols as usize);
        if left >= right {
            return;
        }
        self.scrolling_region.left = (left - 1) as CellCountInt;
        self.scrolling_region.right = (right - 1) as CellCountInt;
        self.set_cursor_pos(1, 1);
    }

    /// SD: scroll the text down by `count` rows. Port of `scrollDown`.
    pub fn scroll_down(&mut self, count: usize) {
        // Preserve our x/y to restore.
        let old_x = self.screen().cursor.x;
        let old_y = self.screen().cursor.y;
        let old_wrap = self.screen().cursor.pending_wrap;

        // This wraps SD and RI but not IL, which leaves images alone.
        let images = self.scroll_images_begin(count, false, ScrollOp::InPlace);

        // Move to the top of the scroll region, then insert lines.
        let left = self.scrolling_region.left;
        let top = self.scrolling_region.top;
        self.screen_mut().cursor_absolute(left, top);
        self.insert_lines(count);

        if let Some(images) = images {
            images.end(self);
        }
        self.screen_mut().cursor_absolute(old_x, old_y);
        self.screen_mut().cursor.pending_wrap = old_wrap;
    }

    /// SU: scroll the text up by `count` rows. Port of `scrollUp`.
    pub fn scroll_up(&mut self, count: usize) {
        // Preserve our x/y to restore.
        let old_x = self.screen().cursor.x;
        let old_y = self.screen().cursor.y;
        let old_wrap = self.screen().cursor.pending_wrap;

        // If the region is at the top with no l/r margins, move scrolled-out
        // text into scrollback via cursor_scroll_above — but only if the screen
        // retains scrollback. On a no-scrollback screen creating scrollback is
        // pure overhead, so fall through to the in-place delete_lines path,
        // unless the region is the full screen (bottom == rows - 1), where
        // cursor_scroll_above's cursor_down_scroll fast path already scrolls
        // without creating scrollback. Port of upstream scrollUp's no_scrollback
        // gate (77190bd02, change 1).
        let creates_scrollback = self.scrolling_region.top == 0
            && self.scrolling_region.left == 0
            && self.scrolling_region.right == self.cols - 1
            && (!self.screen().no_scrollback || self.scrolling_region.bottom == self.rows - 1);

        // This wraps SU and IND but not DL, which leaves images alone.
        let op = if creates_scrollback {
            ScrollOp::WindowShift
        } else {
            ScrollOp::InPlace
        };
        let images = self.scroll_images_begin(count, true, op);

        if creates_scrollback {
            self.screen_mut().kitty_images.mark_dirty();
            let region_height = self.scrolling_region.bottom + 1;
            let adjusted_count = count.min(region_height as usize);
            let bottom = self.scrolling_region.bottom;
            self.screen_mut().cursor_absolute(0, bottom);
            for _ in 0..adjusted_count {
                self.screen_mut().cursor_scroll_above();
            }
            if let Some(images) = images {
                images.end(self);
            }
            self.screen_mut().cursor_absolute(old_x, old_y);
            self.screen_mut().cursor.pending_wrap = old_wrap;
            return;
        }

        // Move to the top of the scroll region, then delete lines.
        let left = self.scrolling_region.left;
        let top = self.scrolling_region.top;
        self.screen_mut().cursor_absolute(left, top);
        self.delete_lines(count);

        if let Some(images) = images {
            images.end(self);
        }
        self.screen_mut().cursor_absolute(old_x, old_y);
        self.screen_mut().cursor.pending_wrap = old_wrap;
    }

    /// Scroll the viewport of the terminal grid. Port of `scrollViewport`.
    pub fn scroll_viewport(&mut self, behavior: ScrollViewport) {
        let s = match behavior {
            ScrollViewport::Top => crate::screen::Scroll::Top,
            ScrollViewport::Bottom => crate::screen::Scroll::Active,
            ScrollViewport::Delta(d) => crate::screen::Scroll::DeltaRow(d),
            ScrollViewport::Row(r) => crate::screen::Scroll::Row(r),
        };
        self.screen_mut().scroll(s);
    }

    // ---- insert / delete lines -----------------------------------------

    /// Handle boundary conditions before shifting a row (insertLines/deleteLines):
    /// split wide chars across scrolling-region boundaries and orphaned spacer
    /// heads at line ends. Port of `rowWillBeShifted`.
    ///
    /// # Safety
    /// `page`/`row` must be live for the active screen.
    unsafe fn row_will_be_shifted(&self, page: *mut Page, row: *mut crate::page::Row) {
        use crate::page::Wide;
        let region = self.scrolling_region;
        let cols = self.cols;
        // SAFETY: page/row live per caller.
        unsafe {
            let base = (*row).cells().ptr((*page).mem());

            // With left or right margins, rows are only partly moved. If the
            // region includes the rightmost column, or either of the 2 leftmost
            // columns, a spacer head no longer belongs to the wide character
            // that wrapped, so it becomes a normal empty cell. A full-width
            // shift moves whole rows, so spacer heads stay with their wide
            // characters and `row_clear_wrap` handles the broken wraps.
            let left_right = region.left > 0 || region.right < cols - 1;
            if left_right && (region.right == cols - 1 || region.left < 2) {
                let end_cell = base.add((*page).size.cols as usize - 1);
                if (*end_cell).wide() == Wide::SpacerHead {
                    (*end_cell).set_wide(Wide::Narrow);
                }
            }

            let left_cell = base.add(region.left as usize);
            let right_cell = base.add(region.right as usize);

            if (*left_cell).wide() == Wide::SpacerTail {
                let wide_cell = base.add(region.left as usize - 1);
                if (*wide_cell).has_grapheme() {
                    (*page).clear_grapheme(wide_cell);
                    (*page).update_row_grapheme_flag(row);
                }
                (*wide_cell).set_codepoint(0);
                (*wide_cell).set_wide(Wide::Narrow);
                (*left_cell).set_wide(Wide::Narrow);
            }

            if (*right_cell).wide() == Wide::Wide {
                let tail_cell = base.add(region.right as usize + 1);
                if (*right_cell).has_grapheme() {
                    (*page).clear_grapheme(right_cell);
                    (*page).update_row_grapheme_flag(row);
                }
                (*right_cell).set_codepoint(0);
                (*right_cell).set_wide(Wide::Narrow);
                (*tail_cell).set_wide(Wide::Narrow);
            }
        }
    }

    /// Moving full-width rows remaps the row coordinates that others cached for
    /// these pages. Port of `invalidateFullWidthRowRange`.
    fn invalidate_full_width_rows(
        &mut self,
        first: *mut crate::pagelist::Node,
        last: *mut crate::pagelist::Node,
    ) {
        let mut node = first;
        loop {
            self.screen_mut().pages.invalidate_node_layout(node);
            if node == last {
                break;
            }
            // SAFETY: `last` is at or after `first` in the live list.
            node = unsafe { (*node).next };
        }
    }

    /// IL: insert `count` blank lines at the cursor row, shifting the region
    /// below down. Port of `insertLines`.
    pub fn insert_lines(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let region = self.scrolling_region;
        let cur = &self.screen().cursor;
        if cur.y < region.top
            || cur.y > region.bottom
            || cur.x < region.left
            || cur.x > region.right
        {
            return;
        }

        // Moving rows moves the placements pinned to them.
        self.screen_mut().kitty_images.mark_dirty();

        let start_y = self.screen().cursor.y;
        let left_right = region.left > 0 || region.right < self.cols - 1;
        let rem = (region.bottom - self.screen().cursor.y + 1) as usize;
        let adjusted_count = count.min(rem);

        // Track a pin at the bottom of the region.
        // SAFETY: cursor pin live; down(rem-1) valid within the region.
        let start_pin = unsafe { (*self.screen().cursor.page_pin).down(rem - 1).unwrap() };
        let cur_p = self.screen_mut().pages.track_pin(start_pin);

        if !left_right {
            // SAFETY: the cursor pin is live, and the region follows it.
            let first = unsafe { (*self.screen().cursor.page_pin).node };
            self.invalidate_full_width_rows(first, start_pin.node);
        }

        let mut y = rem;
        // Traverse from the bottom up.
        while y > 0 {
            // SAFETY: cur_p is a live tracked pin.
            let (cur_row, cur_node) = unsafe { ((*cur_p).row_and_cell().0, (*cur_p).node) };

            if y > adjusted_count {
                // SAFETY: cur_p live; up(adjusted_count) valid.
                let off_p = unsafe { (*cur_p).up(adjusted_count).unwrap() };
                self.shift_row(cur_p, cur_row, cur_node, off_p, left_right);
            } else {
                // Clear the shifted-out row.
                // SAFETY: cur_p live; page/row live.
                unsafe {
                    let page: *mut Page = self.screen().pages.node_page_ptr(cur_node);
                    self.row_will_be_shifted(page, cur_row);
                    self.screen().clear_cells_page(
                        page,
                        cur_row,
                        region.left as usize,
                        region.right as usize + 1,
                    );

                    // A full-width clear leaves a fresh blank row, so nothing
                    // (wrap state, semantic prompt) may be retained from the
                    // row whose storage it recycles. With margins the row keeps
                    // its content outside them, and so its metadata.
                    if !left_right {
                        (*cur_row).reset();
                    }
                }
            }

            // SAFETY: cur_p live.
            unsafe {
                (*cur_p).mark_dirty();
            }
            y -= 1;
            // Move the pin up.
            // SAFETY: cur_p live.
            if let Some(p) = unsafe { (*cur_p).up(1) } {
                unsafe {
                    *cur_p = p;
                }
            }
        }

        self.screen_mut().pages.untrack_pin(cur_p);

        // Rows that moved together keep their soft wraps. A wrap can only break
        // where the neighbor of a row changed.
        if !left_right {
            // SAFETY: the cursor pin is live and every row down to `rem - 1` is
            // inside the active area.
            unsafe {
                let top = *self.screen().cursor.page_pin;

                // The row above the cursor is now followed by a blank row.
                if let Some(p) = top.up(1) {
                    row_clear_wrap(p);
                }

                // The first moved row now follows a blank row.
                if adjusted_count < rem {
                    row_clear_wrap_continuation(top.down(adjusted_count).unwrap());
                }

                // The rows that followed the new bottom row were pushed out of
                // the region, and the row below lost the row it followed.
                row_clear_wrap(top.down(rem - 1).unwrap());
                if let Some(p) = top.down(rem) {
                    row_clear_wrap_continuation(p);
                }
            }
        }

        // Return the cursor to the left margin on the starting row.
        let left = region.left;
        self.screen_mut().cursor_absolute(left, start_y);
        self.screen_mut().cursor.pending_wrap = false;
    }

    /// DL: delete `count` lines from the cursor row, shifting the region below
    /// up. Port of `deleteLines`.
    pub fn delete_lines(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let region = self.scrolling_region;
        let cur = &self.screen().cursor;
        if cur.y < region.top
            || cur.y > region.bottom
            || cur.x < region.left
            || cur.x > region.right
        {
            return;
        }

        // Moving rows moves the placements pinned to them.
        self.screen_mut().kitty_images.mark_dirty();

        let start_y = self.screen().cursor.y;
        let left_right = region.left > 0 || region.right < self.cols - 1;
        let rem = (region.bottom - self.screen().cursor.y + 1) as usize;
        let adjusted_count = count.min(rem);

        // SAFETY: cursor pin live.
        let start_pin = unsafe { *self.screen().cursor.page_pin };
        let cur_p = self.screen_mut().pages.track_pin(start_pin);

        if !left_right {
            // SAFETY: the pin is live, and the region follows it.
            let last = unsafe { start_pin.down(rem - 1).unwrap().node };
            self.invalidate_full_width_rows(start_pin.node, last);
        }

        let mut y = 0usize;
        // Traverse from the top down.
        while y < rem {
            // SAFETY: cur_p live.
            let (cur_row, cur_node) = unsafe { ((*cur_p).row_and_cell().0, (*cur_p).node) };

            if y < rem - adjusted_count {
                // SAFETY: cur_p live; down(adjusted_count) valid.
                let off_p = unsafe { (*cur_p).down(adjusted_count).unwrap() };
                self.shift_row(cur_p, cur_row, cur_node, off_p, left_right);
            } else {
                // SAFETY: cur_p live; page/row live.
                unsafe {
                    let page: *mut Page = self.screen().pages.node_page_ptr(cur_node);
                    self.row_will_be_shifted(page, cur_row);
                    self.screen().clear_cells_page(
                        page,
                        cur_row,
                        region.left as usize,
                        region.right as usize + 1,
                    );

                    // A full-width clear leaves a fresh blank row, so nothing
                    // (wrap state, semantic prompt) may be retained from the
                    // row whose storage it recycles. With margins the row keeps
                    // its content outside them, and so its metadata.
                    if !left_right {
                        (*cur_row).reset();
                    }
                }
            }

            // SAFETY: cur_p live.
            unsafe {
                (*cur_p).mark_dirty();
            }
            y += 1;
            // SAFETY: cur_p live.
            if let Some(p) = unsafe { (*cur_p).down(1) } {
                unsafe {
                    *cur_p = p;
                }
            }
        }

        self.screen_mut().pages.untrack_pin(cur_p);

        // As in `insert_lines`, a wrap only breaks where a neighbor changed.
        if !left_right {
            // SAFETY: the cursor pin is live and every row down to `rem - 1` is
            // inside the active area.
            unsafe {
                let top = *self.screen().cursor.page_pin;

                // The row above the cursor and the row now at the cursor were
                // not adjacent before.
                if let Some(p) = top.up(1) {
                    row_clear_wrap(p);
                }
                row_clear_wrap_continuation(top);

                // The last moved row is now followed by a blank row.
                if adjusted_count < rem {
                    row_clear_wrap(top.down(rem - adjusted_count - 1).unwrap());
                }

                // The row below the region now follows a blank row.
                if let Some(p) = top.down(rem) {
                    row_clear_wrap_continuation(p);
                }
            }
        }

        let left = region.left;
        self.screen_mut().cursor_absolute(left, start_y);
        self.screen_mut().cursor.pending_wrap = false;
    }

    /// Shift a row's cells from `off_p`/`off_row` into `cur_p`/`cur_row`,
    /// handling same-page (swap/move) and cross-page (clone) cases. Shared inner
    /// loop of insert/delete lines.
    fn shift_row(
        &mut self,
        cur_p: *mut Pin,
        cur_row: *mut crate::page::Row,
        cur_node: *mut crate::pagelist::Node,
        off_p: Pin,
        left_right: bool,
    ) {
        let region = self.scrolling_region;
        // SAFETY: pins/rows live throughout.
        unsafe {
            let (off_row, off_node) = (off_p.row_and_cell().0, off_p.node);

            let cur_page: *mut Page = self.screen().pages.node_page_ptr(cur_node);
            let off_page: *mut Page = self.screen().pages.node_page_ptr(off_node);
            self.row_will_be_shifted(cur_page, cur_row);
            self.row_will_be_shifted(off_page, off_row);

            // src = off, dst = cur.
            if off_node != cur_node {
                // Cross-page: clone the (partial) row. This may replace or
                // split the destination node. The caller only reaches rows
                // through tracked pins afterwards, so the result is not needed.
                let y = (*cur_p).y as usize;
                self.screen_mut().clone_partial_row_grow_capacity(
                    cur_node,
                    y,
                    off_page,
                    off_row,
                    region.left as usize,
                    region.right as usize + 1,
                );
            } else if !left_right {
                // Same page, full width: swap the whole Row structs.
                std::ptr::swap(cur_row, off_row);
                (*cur_page).assert_integrity();
            } else {
                // Same page, l/r margins: move the cell range.
                (*cur_page).move_cells(
                    off_row,
                    region.left as usize,
                    cur_row,
                    region.left as usize,
                    (region.right - region.left) as usize + 1,
                );
            }
        }
    }

    // ---- insert / delete / erase chars ---------------------------------

    /// ICH: insert `count` blank cells at the cursor, shifting cells right. Port
    /// of `insertBlanks`.
    pub fn insert_blanks(&mut self, count: usize) {
        // Unset pending wrap BEFORE the region check (matches xterm/upstream).
        self.screen_mut().cursor.pending_wrap = false;
        if count == 0 {
            return;
        }
        let region = self.scrolling_region;
        if self.screen().cursor.x < region.left || self.screen().cursor.x > region.right {
            return;
        }

        use crate::page::Wide;
        let cursor_x = self.screen().cursor.x;
        // SAFETY: cursor page/row/cell live throughout.
        unsafe {
            let page: *mut Page = self.screen().cursor_page();
            let row = self.screen().cursor.page_row;
            let left: *mut Cell = self.screen().cursor.page_cell;

            // Wide spacer tail at cursor: erase the previous cell too.
            if (*self.screen().cursor.page_cell).wide() == Wide::SpacerTail {
                debug_assert!(cursor_x > 0);
                self.screen().clear_cells_page(
                    page,
                    row,
                    cursor_x as usize - 1,
                    cursor_x as usize + 1,
                );
            }

            let rem = (region.right - cursor_x + 1) as usize;

            // If the cell at the right margin is wide, its spacer tail is
            // outside the region; clear both halves up front.
            {
                let right_cell = left.add(rem - 1);
                if (*right_cell).wide() == Wide::Wide {
                    let rx = cursor_x as usize + rem - 1;
                    self.screen().clear_cells_page(page, row, rx, rx + 2);
                }
            }

            let adjusted_count = count.min(rem);
            let scroll_amount = rem - adjusted_count;
            if scroll_amount > 0 {
                (*page).pause_integrity_checks(true);

                // If the last cell we're shifting is wide, clear it.
                let end_idx = cursor_x as usize + scroll_amount - 1;
                let end = left.add(scroll_amount - 1);
                if (*end).wide() == Wide::Wide {
                    debug_assert!((*end.add(1)).wide() == Wide::SpacerTail);
                    self.screen()
                        .clear_cells_page(page, row, end_idx, end_idx + 2);
                }

                // Work backwards so we don't overwrite data.
                let mut xi = scroll_amount as isize - 1;
                while xi >= 0 {
                    let src = left.add(xi as usize);
                    let dst = left.add(xi as usize + adjusted_count);
                    (*page).swap_cells(src, dst);
                    xi -= 1;
                }
                (*page).pause_integrity_checks(false);
            }

            // Insert the blanks (preserving bg color).
            self.screen().clear_cells_page(
                page,
                row,
                cursor_x as usize,
                cursor_x as usize + adjusted_count,
            );
        }

        self.screen_mut().cursor_mark_dirty();
    }

    /// DCH: delete `count` cells at the cursor, shifting cells left. Port of
    /// `deleteChars`.
    pub fn delete_chars(&mut self, count_req: usize) {
        if count_req == 0 {
            return;
        }
        let region = self.scrolling_region;
        if self.screen().cursor.x < region.left || self.screen().cursor.x > region.right {
            return;
        }

        let cursor_x = self.screen().cursor.x;
        let rem = (region.right - cursor_x + 1) as usize;
        let count = count_req.min(rem);

        self.screen_mut().split_cell_boundary(cursor_x);
        self.screen_mut()
            .split_cell_boundary(cursor_x + count as CellCountInt);
        self.screen_mut().split_cell_boundary(region.right + 1);

        let scroll_amount = rem - count;
        // SAFETY: cursor page/row/cell live throughout.
        unsafe {
            let page: *mut Page = self.screen().cursor_page();
            let row = self.screen().cursor.page_row;
            let left: *mut Cell = self.screen().cursor.page_cell;

            let mut clear_start = cursor_x as usize;
            if scroll_amount > 0 {
                (*page).pause_integrity_checks(true);
                for xi in 0..scroll_amount {
                    let src = left.add(xi + count);
                    let dst = left.add(xi);
                    (*page).swap_cells(src, dst);
                }
                (*page).pause_integrity_checks(false);
                clear_start = cursor_x as usize + scroll_amount;
            }

            // Clear the vacated cells (preserving bg).
            self.screen()
                .clear_cells_page(page, row, clear_start, cursor_x as usize + rem);
        }

        self.screen_mut().cursor_reset_wrap();
        self.screen_mut().cursor_mark_dirty();
    }

    /// DECIC: insert `count` blank columns at the cursor column in every row of
    /// the scrolling region. The cursor does not move. Does nothing if the
    /// cursor is outside the region. Port of `insertColumns`.
    pub fn insert_columns(&mut self, count: usize) {
        self.for_each_region_row(|t| t.insert_blanks(count));
    }

    /// DECDC: delete `count` columns at the cursor column in every row of the
    /// scrolling region. The cursor does not move. Does nothing if the cursor is
    /// outside the region. Port of `deleteColumns`.
    pub fn delete_columns(&mut self, count: usize) {
        self.for_each_region_row(|t| t.delete_chars(count));
    }

    /// Run `f` with the cursor on each row of the scrolling region, in the
    /// cursor's column, if the cursor is inside the region.
    fn for_each_region_row(&mut self, mut f: impl FnMut(&mut Self)) {
        if !self.cursor_in_scrolling_region() {
            return;
        }
        let (x, y) = (self.screen().cursor.x, self.screen().cursor.y);
        for row in self.scrolling_region.top..=self.scrolling_region.bottom {
            self.screen_mut().cursor_absolute(x, row);
            f(self);
        }
        self.screen_mut().cursor_absolute(x, y);
    }

    /// DECBI: on the left margin, shift the scrolling region one column right.
    /// Otherwise move the cursor one column left. Port of `backIndex`.
    pub fn back_index(&mut self) {
        self.screen_mut().cursor.pending_wrap = false;
        let x = self.screen().cursor.x;
        if x == self.scrolling_region.left {
            self.insert_columns(1);
        } else if x > 0 {
            self.screen_mut().cursor_left(1);
        }
    }

    /// DECFI: on the right margin, shift the scrolling region one column left.
    /// Otherwise move the cursor one column right. Port of `forwardIndex`.
    pub fn forward_index(&mut self) {
        self.screen_mut().cursor.pending_wrap = false;
        let (x, y) = (self.screen().cursor.x, self.screen().cursor.y);
        if x == self.scrolling_region.right {
            // Scrolling left deletes the region's left-most column, not the one
            // under the cursor.
            let left = self.scrolling_region.left;
            self.screen_mut().cursor_absolute(left, y);
            self.delete_columns(1);
            self.screen_mut().cursor_absolute(x, y);
        } else if x < self.cols - 1 {
            self.screen_mut().cursor_right(1);
        }
    }

    /// True if the cursor is inside the scrolling region, including the left and
    /// right margins. Port of `cursorInScrollingRegion`.
    fn cursor_in_scrolling_region(&self) -> bool {
        let cursor = &self.screen().cursor;
        let region = &self.scrolling_region;
        (region.left..=region.right).contains(&cursor.x)
            && (region.top..=region.bottom).contains(&cursor.y)
    }

    /// ECH: erase `count` cells at the cursor. Port of `eraseChars`.
    pub fn erase_chars(&mut self, count_req: usize) {
        use crate::page::Wide;
        let cursor_x = self.screen().cursor.x;
        let remaining = self.cols - cursor_x;
        let mut count = count_req.max(1).min(remaining as usize) as CellCountInt;

        // If our last cell is wide we must also clear the cell beyond it.
        if count != remaining {
            // SAFETY: cursor_cell_right in bounds since count < remaining.
            let last = unsafe { self.screen().cursor_cell_right(count - 1) };
            if unsafe { (*last).wide() } == Wide::Wide {
                count += 1;
            }
        }

        self.screen_mut().split_cell_boundary(cursor_x);
        self.screen_mut().split_cell_boundary(cursor_x + count);
        self.screen_mut().cursor_reset_wrap();
        self.screen_mut().cursor_mark_dirty();

        // SAFETY: cursor page/row live.
        unsafe {
            let page: *mut Page = self.screen().cursor_page();
            let row = self.screen().cursor.page_row;
            if self.screen().protected_mode != ProtectedMode::Iso {
                self.screen().clear_cells_page(
                    page,
                    row,
                    cursor_x as usize,
                    (cursor_x + count) as usize,
                );
            } else {
                self.screen().clear_unprotected_cells_page(
                    page,
                    row,
                    cursor_x as usize,
                    (cursor_x + count) as usize,
                );
            }
        }
    }

    /// EL: erase the line. Port of `eraseLine`.
    pub fn erase_line(&mut self, mode: crate::csi::EraseLine, protected_req: bool) {
        use crate::csi::EraseLine;
        use crate::page::Wide;

        let cursor_x = self.screen().cursor.x;
        let (start, end): (usize, usize) = match mode {
            EraseLine::Right => {
                let mut x = cursor_x;
                // Wide spacer tail at cursor: erase the previous cell too.
                // SAFETY: cursor cell live.
                if x > 0 && unsafe { (*self.screen().cursor.page_cell).wide() } == Wide::SpacerTail
                {
                    x -= 1;
                }
                self.screen_mut().cursor_reset_wrap();
                (x as usize, self.cols as usize)
            }
            EraseLine::Left => {
                let mut x = cursor_x;
                // SAFETY: cursor cell live.
                if unsafe { (*self.screen().cursor.page_cell).wide() } == Wide::Wide {
                    x += 1;
                }
                (0, x as usize + 1)
            }
            EraseLine::Complete => {
                // Xterm preserves the wrap for EL2, but it also doesn't reflow
                // rows when resizing. Since we do, the erased row must no longer
                // continue onto the next row.
                self.screen_mut().cursor_reset_wrap();
                (0, self.cols as usize)
            }
            EraseLine::RightUnlessPendingWrap | EraseLine::Other(_) => {
                // Not reachable from the CSI dispatch (a stream concern); match
                // upstream's "unimplemented erase line mode" no-op.
                return;
            }
        };

        self.screen_mut().cursor.pending_wrap = false;
        self.screen_mut().cursor_mark_dirty();

        let protected = self.screen().protected_mode == ProtectedMode::Iso || protected_req;

        // SAFETY: cursor page/row live.
        unsafe {
            let page: *mut Page = self.screen().cursor_page();
            let row = self.screen().cursor.page_row;
            if !protected {
                self.screen().clear_cells_page(page, row, start, end);
            } else {
                self.screen()
                    .clear_unprotected_cells_page(page, row, start, end);
            }
        }
    }

    /// Clear the image placements that are visible after an erase, and keep those
    /// that are wholly in scrollback.
    fn clear_visible_images(&mut self) {
        let geo = crate::kitty::TerminalGeometry::new(
            self.cols,
            self.rows,
            self.width_px,
            self.height_px,
        );
        let screen = self.screen_mut();
        screen.kitty_images.clear_screen(&mut screen.pages, &geo);
    }

    /// Whether the last row of the active area that isn't blank belongs to a
    /// prompt. Port of the `at_prompt` block in `eraseDisplay`.
    fn last_text_row_is_prompt(&self) -> bool {
        use crate::point::Point;
        let mut it = self.screen().pages.row_iterator(
            crate::pagelist::Direction::LeftUp,
            Point::active(0, 0),
            None,
        );
        // SAFETY: the iterator yields live pins, and `cols` cells are readable
        // from the start of each row.
        unsafe {
            while let Some(p) = it.next() {
                let (row, _) = p.row_and_cell();
                if (*row).semantic_prompt() != RowSemanticPrompt::None {
                    return true;
                }
                if (*row).blank() {
                    continue;
                }
                let page = p.page();
                let cells = std::slice::from_raw_parts(
                    (*page).get_cells(row) as *const Cell,
                    (*page).size.cols as usize,
                );
                // Blank rows below the prompt say nothing. Text without a mark
                // is command output.
                if Cell::has_text_any(cells) {
                    return false;
                }
            }
        }
        false
    }

    /// ED: erase the display. Port of `eraseDisplay`.
    pub fn erase_display(&mut self, mode: crate::csi::EraseDisplay, protected_req: bool) {
        use crate::csi::{EraseDisplay, EraseLine};
        use crate::point::Point;

        let protected = self.screen().protected_mode == ProtectedMode::Iso || protected_req;

        match mode {
            EraseDisplay::ScrollComplete => {
                self.screen_mut().scroll_clear();
                self.screen_mut().cursor.pending_wrap = false;
                self.clear_visible_images();
            }
            EraseDisplay::Complete => {
                // Scroll first if the last non-blank row is a prompt and no
                // command is running, so Ctrl+L keeps the output above the
                // prompt in scrollback (see upstream #905). While a command
                // runs, the erase comes from the command itself.
                //
                // `seen` matters for speed: without it every erase would read
                // the blank rows at the bottom of a screen that can't have a
                // prompt.
                let screen = self.screen();
                if self.screens.active_key() == ScreenKey::Primary
                    && screen.semantic_prompt.seen
                    && screen.cursor.semantic_content != crate::page::SemanticContent::Output
                    && self.last_text_row_is_prompt()
                {
                    self.screen_mut().scroll_clear();
                }

                self.screen_mut()
                    .clear_rows(Point::active(0, 0), None, protected);
                self.screen_mut().cursor.pending_wrap = false;
                self.clear_visible_images();
                self.flags.dirty.clear = true;
            }
            EraseDisplay::Below => {
                // All cells to the right (including the cursor), then all rows
                // below.
                self.erase_line(EraseLine::Right, protected_req);
                let y = self.screen().cursor.y;
                if y + 1 < self.rows {
                    self.screen_mut()
                        .clear_rows(Point::active(0, (y + 1) as u32), None, protected);
                }
                debug_assert!(!self.screen().cursor.pending_wrap);
            }
            EraseDisplay::Above => {
                // Erase to the left (including the cursor), then all rows above.
                self.erase_line(EraseLine::Left, protected_req);
                let y = self.screen().cursor.y;
                if y > 0 {
                    self.screen_mut().clear_rows(
                        Point::active(0, 0),
                        Some(Point::active(0, (y - 1) as u32)),
                        protected,
                    );
                }
                debug_assert!(!self.screen().cursor.pending_wrap);
            }
            EraseDisplay::Scrollback => {
                self.screen_mut().erase_history(None);
            }
        }
    }

    // ---- DECALN --------------------------------------------------------

    /// DECALN: reset margins and fill the whole screen with 'E'. Port of `decaln`.
    pub fn decaln(&mut self) {
        use crate::page::{Cell as PCell, ContentTag};

        // Clear stylistic attributes but keep fg/bg colors.
        let old_style = self.screen().cursor.style;
        let new_style = Style {
            bg_color: old_style.bg_color,
            fg_color: old_style.fg_color,
            ..Style::default()
        };
        self.screen_mut().cursor.style = new_style;
        if self.screen_mut().manual_style_update().is_err() {
            self.screen_mut().cursor.style = old_style;
            let _ = self.screen_mut().manual_style_update();
            return;
        }

        // Reset margins and origin, move to top-left.
        self.scrolling_region = ScrollingRegion {
            top: 0,
            bottom: self.rows - 1,
            left: 0,
            right: self.cols - 1,
        };
        self.modes.set(Mode::Origin, false);
        self.set_cursor_pos(1, 1);

        // clearRows (NOT eraseDisplay: do not respect protected attrs).
        self.screen_mut()
            .clear_rows(crate::point::Point::active(0, 0), None, false);

        // Fill with 'E' by moving the cursor down row by row.
        loop {
            let style_id = self.screen().cursor.style_id;
            // SAFETY: cursor page/row live.
            unsafe {
                let page: *mut Page = self.screen().cursor_page();
                let row = self.screen().cursor.page_row;
                let cols = (*page).size.cols as usize;
                let base = (*row).cells().ptr((*page).mem());
                (*row).mark_written();
                let mut cell = PCell::default();
                cell.set_content_tag(ContentTag::Codepoint);
                cell.set_codepoint('E' as u32);
                cell.set_style_id(style_id);
                for x in 0..cols {
                    base.add(x).write(cell);
                }
                if style_id != style::DEFAULT_ID {
                    let mem = (*page).memory_mut();
                    (*page).styles().use_multiple(mem, style_id, cols as u16);
                    (*row).set_styled(true);
                }
                (*page).assert_integrity();
            }
            self.screen_mut().cursor_mark_dirty();
            if self.screen().cursor.y == self.rows - 1 {
                break;
            }
            self.screen_mut().cursor_down(1);
        }

        self.set_cursor_pos(1, 1);
    }

    // ---- SGR -----------------------------------------------------------

    /// Set a style attribute (SGR). Port of `setAttribute` (Terminal + Screen).
    pub fn set_attribute(&mut self, attr: crate::sgr::Attribute) {
        use crate::page::style::{Color, Underline as StyleUnderline};
        use crate::sgr::Attribute;

        let old_style = self.screen().cursor.style;

        // Map the underline (sgr) enum to the (style) enum by discriminant.
        let map_underline = |u: crate::sgr::Underline| -> StyleUnderline {
            match u {
                crate::sgr::Underline::None => StyleUnderline::None,
                crate::sgr::Underline::Single => StyleUnderline::Single,
                crate::sgr::Underline::Double => StyleUnderline::Double,
                crate::sgr::Underline::Curly => StyleUnderline::Curly,
                crate::sgr::Underline::Dotted => StyleUnderline::Dotted,
                crate::sgr::Underline::Dashed => StyleUnderline::Dashed,
            }
        };

        {
            let style = &mut self.screen_mut().cursor.style;
            match attr {
                Attribute::Unset => *style = Style::default(),
                Attribute::Bold => style.flags.bold = true,
                Attribute::ResetBold => {
                    // Bold and faint share the reset SGR code.
                    style.flags.bold = false;
                    style.flags.faint = false;
                }
                Attribute::Italic => style.flags.italic = true,
                Attribute::ResetItalic => style.flags.italic = false,
                Attribute::Faint => style.flags.faint = true,
                Attribute::Underline(v) => style.flags.underline = map_underline(v),
                Attribute::UnderlineColor(rgb) => {
                    style.underline_color = Color::Rgb(rgb);
                }
                Attribute::UnderlineColor256(idx) => {
                    style.underline_color = Color::Palette(idx);
                }
                Attribute::ResetUnderlineColor => style.underline_color = Color::None,
                Attribute::Overline => style.flags.overline = true,
                Attribute::ResetOverline => style.flags.overline = false,
                Attribute::Blink => style.flags.blink = true,
                Attribute::ResetBlink => style.flags.blink = false,
                Attribute::Inverse => style.flags.inverse = true,
                Attribute::ResetInverse => style.flags.inverse = false,
                Attribute::Invisible => style.flags.invisible = true,
                Attribute::ResetInvisible => style.flags.invisible = false,
                Attribute::Strikethrough => style.flags.strikethrough = true,
                Attribute::ResetStrikethrough => style.flags.strikethrough = false,
                Attribute::DirectColorFg(rgb) => style.fg_color = Color::Rgb(rgb),
                Attribute::DirectColorBg(rgb) => style.bg_color = Color::Rgb(rgb),
                Attribute::Fg8(n) => style.fg_color = Color::Palette(n as u8),
                Attribute::Bg8(n) => style.bg_color = Color::Palette(n as u8),
                Attribute::ResetFg => style.fg_color = Color::None,
                Attribute::ResetBg => style.bg_color = Color::None,
                Attribute::Fg8Bright(n) => style.fg_color = Color::Palette(n as u8),
                Attribute::Bg8Bright(n) => style.bg_color = Color::Palette(n as u8),
                Attribute::Fg256(idx) => style.fg_color = Color::Palette(idx),
                Attribute::Bg256(idx) => style.bg_color = Color::Palette(idx),
                Attribute::Unknown(_) => return,
            }
        }

        // If the style didn't change, our style id is already correct.
        if self.screen().cursor.style == old_style {
            return;
        }

        if self.screen_mut().manual_style_update().is_err() {
            // Revert to the old style; if that fails, revert to default.
            self.screen_mut().cursor.style = old_style;
            if self.screen_mut().manual_style_update().is_err() {
                self.screen_mut().cursor.style = Style::default();
                let _ = self.screen_mut().manual_style_update();
            }
        }
    }

    /// Change how many bytes of scrollback the primary screen may keep. `None`
    /// removes the limit. Zero disables scrollback and erases what is there. The
    /// alternate screen never has scrollback. Port of `setScrollbackMaxBytes`.
    pub fn set_scrollback_max_bytes(&mut self, max: Option<usize>) {
        let primary = self.screens.primary_mut();
        primary.pages.set_max_bytes(max);
        primary.no_scrollback = max == Some(0);
        // Dropping history drops the placements attached to it.
        primary.kitty_images.mark_dirty();
        if primary.no_scrollback {
            primary.erase_history(None);
        }
    }

    /// Change how many lines of scrollback the primary screen may keep. `None`
    /// removes the limit. Port of `setScrollbackMaxLines`.
    pub fn set_scrollback_max_lines(&mut self, max: Option<usize>) {
        let primary = self.screens.primary_mut();
        primary.pages.set_max_lines(max);
        primary.kitty_images.mark_dirty();
    }

    /// Set the total kitty-graphics image storage byte limit across all
    /// screens (config `image-storage-limit`), evicting oldest images as
    /// needed; `limit == 0` disables kitty graphics and clears stored images.
    /// The engine defaults to 320 MB per screen (upstream's default); the app
    /// should call this on startup and config reload. Port of
    /// `Terminal.setKittyGraphicsSizeLimit` (`Terminal.zig:3243-3255`).
    pub fn set_kitty_graphics_size_limit(&mut self, limit: usize) {
        self.screens.set_kitty_image_storage_limit(limit);
    }

    // ---- alt-screen / reset --------------------------------------------

    /// Build the [`screen::Options`] a lazily-initialized screen should be
    /// created with, using the terminal's *current* dimensions. Mirrors the
    /// `.{ .cols = self.cols, .rows = self.rows, .max_scrollback = ... }` block
    /// upstream passes to `screens.getInit`: the primary inherits the primary's
    /// scrollback budget, the alternate screen never keeps scrollback.
    fn screen_opts(&self, key: ScreenKey) -> crate::screen::Options {
        let max_scrollback = match key {
            ScreenKey::Primary => self.screens.get(ScreenKey::Primary).map_or(0, |s| {
                let m = s.pages.explicit_max_size();
                if m == usize::MAX { 0 } else { m }
            }),
            ScreenKey::Alternate => 0,
        };
        crate::screen::Options {
            cols: self.cols,
            rows: self.rows,
            max_scrollback,
        }
    }

    /// Switch the active screen (primary↔alternate). Copies charset, clears
    /// selection, ends hyperlink state on the old screen. Returns the previous
    /// active key if a switch happened. Port of `switchScreen`.
    pub fn switch_screen(&mut self, key: ScreenKey) -> Option<ScreenKey> {
        if self.screens.active_key() == key {
            return None;
        }
        let old_key = self.screens.active_key();

        // End hyperlink state on the current (old) screen.
        self.screen_mut().end_hyperlink();
        let old_charset = self.screen().charset;
        let old_dirty = self.screen().kitty_images.dirty;
        let created = self.screens.get(key).is_none();
        let images = self
            .screens
            .get(ScreenKey::Primary)
            .map(|primary| Screen::inherit_image_settings(&primary.kitty_images));

        // Ensure the target screen exists. Build the init options from the
        // CURRENT terminal dimensions so a lazily-created alternate screen
        // matches the (possibly resized) terminal, not its construction-time
        // size. See `ScreenSet::get_init`.
        let opts = self.screen_opts(key);
        let new = self.screens.get_init(key, opts);
        debug_assert_eq!(new.cursor.hyperlink_id, 0);
        if created && let Some(images) = images {
            new.kitty_images = images;
        }
        new.charset = old_charset;
        new.clear_selection();
        // Each screen has its own counter, and a consumer that last read the old
        // screen compares its value with this one, so move past both.
        new.kitty_images.dirty = new.kitty_images.dirty.max(old_dirty).wrapping_add(1);

        self.flags.dirty.clear = true;
        self.screens.switch_to(key);
        Some(old_key)
    }

    /// Switch screens via a DEC mode (47/1047/1049) with its clear/save/restore
    /// semantics. Port of `switchScreenMode`.
    pub fn switch_screen_mode(&mut self, mode: SwitchScreenMode, enabled: bool) {
        use crate::csi::{EraseDisplay, EraseLine};
        let _ = EraseLine::Right; // silence unused import if path unused

        match mode {
            SwitchScreenMode::M47 => {}
            SwitchScreenMode::M1047 => {
                // Disabling 1047 while on alt: clear the alt screen.
                if !enabled && self.screens.active_key() == ScreenKey::Alternate {
                    self.erase_display(EraseDisplay::Complete, false);
                }
            }
            SwitchScreenMode::M1049 => {
                // Enabling 1049 always saves the cursor.
                if enabled {
                    self.save_cursor();
                }
            }
        }

        let to = if enabled {
            ScreenKey::Alternate
        } else {
            ScreenKey::Primary
        };
        let old = self.switch_screen(to);

        match mode {
            SwitchScreenMode::M47 | SwitchScreenMode::M1047 => {
                if let Some(old_key) = old {
                    let src = self.screens.get(old_key).unwrap().cursor.to_copy();
                    self.screen_mut().cursor_copy(&src);
                }
            }
            SwitchScreenMode::M1049 => {
                if enabled {
                    debug_assert_eq!(self.screens.active_key(), ScreenKey::Alternate);
                    self.erase_display(EraseDisplay::Complete, false);
                    if let Some(old_key) = old {
                        let src = self.screens.get(old_key).unwrap().cursor.to_copy();
                        self.screen_mut().cursor_copy(&src);
                    }
                } else {
                    debug_assert_eq!(self.screens.active_key(), ScreenKey::Primary);
                    self.restore_cursor();
                }
            }
        }
    }

    /// Full reset (RIS). Port of `fullReset`.
    pub fn full_reset(&mut self) {
        self.screens.switch_to(ScreenKey::Primary);
        self.screens.remove(ScreenKey::Alternate);
        self.screen_mut().reset();

        self.modes.reset();
        self.flags = Flags {
            // Visibility belongs to the view, and scrollback pulling to the pty
            // configuration, so neither is terminal state.
            visible: self.flags.visible,
            resize_pull_scrollback: self.flags.resize_pull_scrollback,
            xt_checksum: self.default_xt_checksum,
            ..Flags::default()
        };
        self.tabstops.reset(TABSTOP_INTERVAL);
        self.previous_char = None;
        self.pwd.clear();
        self.title.clear();
        self.status_display = StatusDisplay::Main;
        self.scrolling_region = ScrollingRegion {
            top: 0,
            bottom: self.rows - 1,
            left: 0,
            right: self.cols - 1,
        };
        self.set_cursor_style(crate::stream::CursorStyle::Default);
        self.colors.palette.reset_all();
        self.flags.dirty.clear = true;
    }

    /// DECSTR: reset the modes and state a program may have left behind, without
    /// clearing the screen or moving the cursor. Beyond the VT510 manual, this
    /// also resets what xterm does: left and right margins, the cursor style,
    /// the palette, modifyOtherKeys and the checksum variant. Port of
    /// `softReset`.
    pub fn soft_reset(&mut self) {
        for mode in [
            Mode::CursorVisible,
            Mode::Insert,
            Mode::Origin,
            Mode::Wraparound,
            Mode::ReverseWrap,
            Mode::ReverseWrapExtended,
            Mode::DisableKeyboard,
            Mode::CursorKeys,
            Mode::KeypadKeys,
            Mode::EnableLeftAndRightMargin,
        ] {
            self.modes.set(mode, self.modes.default_value(mode));
        }

        self.scrolling_region = ScrollingRegion {
            top: 0,
            bottom: self.rows - 1,
            left: 0,
            right: self.cols - 1,
        };

        let screen = self.screen_mut();
        screen.cursor.style = Style::default();
        screen
            .manual_style_update()
            .expect("default-style update cannot fail");
        screen.cursor.protected = false;
        // xterm also forgets which protection mode was used last, so erasing
        // after a soft reset no longer skips ISO (SPA) protected cells.
        screen.protected_mode = ProtectedMode::Off;
        screen.charset = charsets::CharsetState::default();
        // A saved cursor now restores to the home position with the defaults.
        screen.saved_cursor = None;

        self.status_display = StatusDisplay::Main;
        self.flags.modify_other_keys_2 = false;
        self.flags.xt_checksum = self.default_xt_checksum;
        self.set_cursor_style(crate::stream::CursorStyle::Default);

        // As OSC 104 with no arguments would. Dynamic colors are kept.
        if self.colors.palette.mask.count() > 0 {
            self.colors.palette.reset_all();
            self.flags.dirty.palette = true;
        }
    }

    /// Set the reported pwd (OSC 7). Port of `setPwd`.
    pub fn set_pwd(&mut self, pwd: &[u8]) {
        self.pwd.clear();
        self.pwd.extend_from_slice(pwd);
    }

    /// The reported pwd, if any. Port of `getPwd`.
    pub fn get_pwd(&self) -> Option<&[u8]> {
        if self.pwd.is_empty() {
            None
        } else {
            Some(&self.pwd)
        }
    }

    /// Set the window title (OSC 0/2). Port of `setTitle`.
    pub fn set_title(&mut self, t: &[u8]) {
        self.title.clear();
        self.title.extend_from_slice(t);
    }

    /// The window title, if any. Port of `getTitle`.
    pub fn get_title(&self) -> Option<&[u8]> {
        if self.title.is_empty() {
            None
        } else {
            Some(&self.title)
        }
    }

    /// Print a string (sequence of codepoints). Port of `printString`.
    ///
    /// `\n` is special-cased to carriage-return + linefeed, matching Zig's
    /// `printString` (it is not simply passed through to `print`, which
    /// would treat it as a printable codepoint).
    pub fn print_string(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\n' {
                self.carriage_return();
                self.linefeed();
            } else {
                self.print(c as u32);
            }
        }
    }

    /// Repeat the previously-printed character `count` times (REP, `CSI b`).
    /// A no-op if nothing has been printed yet. `count` is clamped to a minimum
    /// of 1. Port of `printRepeat`.
    pub fn print_repeat(&mut self, count_req: usize) {
        if let Some(c) = self.previous_char {
            let count = count_req.max(1);
            for _ in 0..count {
                self.print(c);
            }
        }
    }

    /// The active viewport as plain text (soft-wrap boundaries kept as newlines).
    /// Port of `plainString` (via `Screen::dump_string`, `unwrap=false`).
    pub fn plain_string(&self) -> String {
        self.screen()
            .dump_string(crate::point::Tag::Viewport, false)
    }

    /// The active viewport as plain text with soft-wrapped rows joined. Port of
    /// `plainStringUnwrapped` (`unwrap=true`).
    pub fn plain_string_unwrapped(&self) -> String {
        self.screen().dump_string(crate::point::Tag::Viewport, true)
    }

    // ---- resize / deccolm ---------------------------------------------------

    /// Resize the grid and leave the pixel size as it was. A zero dimension is
    /// ignored; use [`resize_with`](Self::resize_with) to detect that.
    pub fn resize(&mut self, cols: CellCountInt, rows: CellCountInt) {
        let _ = self.resize_with(TerminalResize {
            cols,
            rows,
            cell_size_px: None,
        });
    }

    /// Resize the terminal. Port of `resize`.
    ///
    /// Every valid resize turns synchronized output off and applies the pixel
    /// size, even if the grid size is unchanged. A changed grid also resets the
    /// scrolling region, and the tab stops if the width changed.
    ///
    /// # Errors
    ///
    /// Returns [`ResizeError::InvalidValue`], and changes nothing, if either
    /// dimension is zero.
    pub fn resize_with(&mut self, opts: TerminalResize) -> Result<(), ResizeError> {
        let TerminalResize { cols, rows, .. } = opts;
        if cols == 0 || rows == 0 {
            return Err(ResizeError::InvalidValue);
        }
        if let Some(cell) = opts.cell_size_px {
            self.width_px = u32::from(cols).saturating_mul(cell.width);
            self.height_px = u32::from(rows).saturating_mul(cell.height);
        }
        self.modes.set(Mode::SynchronizedOutput, false);

        // If our cols/rows didn't change then we're done.
        if self.cols == cols && self.rows == rows {
            return Ok(());
        }

        // Resize our tabstops.
        if self.cols != cols {
            self.tabstops = Tabstops::new(cols as usize, TABSTOP_INTERVAL);
        }

        let redraw = self.flags.shell_redraws_prompt;
        let pull_scrollback = self.flags.resize_pull_scrollback;
        let reflow = self.modes.get(Mode::Wraparound);

        // Resize primary screen, which supports reflow. The primary screen is
        // always initialized, so the passed opts are ignored; they are only
        // consulted when a screen is first created.
        let primary_opts = self.screen_opts(ScreenKey::Primary);
        self.screens
            .get_init(ScreenKey::Primary, primary_opts)
            .resize(Resize {
                cols,
                rows,
                reflow,
                prompt_redraw: redraw,
                pull_scrollback,
            });

        // Alternate screen, if it exists, doesn't reflow.
        if self.screens.get(ScreenKey::Alternate).is_some() {
            let alt_opts = self.screen_opts(ScreenKey::Alternate);
            self.screens
                .get_init(ScreenKey::Alternate, alt_opts)
                .resize(Resize {
                    cols,
                    rows,
                    reflow: false,
                    prompt_redraw: Redraw::False,
                    pull_scrollback,
                });
        }

        // Whenever we resize we just mark it as a screen clear.
        self.flags.dirty.clear = true;

        // Set our size.
        self.cols = cols;
        self.rows = rows;

        // Reset the scrolling region.
        self.scrolling_region = ScrollingRegion {
            top: 0,
            bottom: rows - 1,
            left: 0,
            right: cols - 1,
        };
        Ok(())
    }

    /// DECCOLM: switch between 80 and 132 columns. Port of `deccolm`.
    ///
    /// `cols132` selects 132-column mode when true, 80-column when false.
    pub fn deccolm(&mut self, cols132: bool) {
        // If DEC mode 40 (enable_mode_3) isn't enabled, then this is
        // ignored. We also make sure we don't have deccolm set because we
        // want to fully ignore set mode.
        if !self.modes.get(Mode::EnableMode3) {
            self.modes.set(Mode::Column132, false);
            return;
        }

        // Enable it.
        self.modes.set(Mode::Column132, cols132);

        // Resize to the requested size.
        let new_cols: CellCountInt = if cols132 { 132 } else { 80 };
        self.resize(new_cols, self.rows);

        // Erase our display and move our cursor.
        self.erase_display(crate::csi::EraseDisplay::Complete, false);
        self.set_cursor_pos(1, 1);
    }

    // ---- OSC 133 semantic prompt --------------------------------------------

    /// OSC 133 dispatch. Port of `semanticPrompt`.
    pub fn semantic_prompt(&mut self, cmd: &crate::osc::SemanticPrompt) {
        use crate::osc::SemanticPromptAction as A;
        use crate::screen::SemanticContentSet;

        match cmd.action {
            A::FreshLine => self.semantic_prompt_fresh_line(),

            A::FreshLineNewPrompt => {
                // "First do a fresh-line."
                self.semantic_prompt_fresh_line();

                // A new prompt starts its own line, so it ends any wrap onto
                // this row. P doesn't: shells send it at column 0 to repaint a
                // row of their own wrapped prompt.
                // SAFETY: the cursor pin and row are live.
                unsafe {
                    let cursor = &self.screen().cursor;
                    if cursor.x == 0 && (*cursor.page_row).wrap_continuation() {
                        let pin = *cursor.page_pin;
                        row_clear_wrap_continuation(pin);
                        if let Some(up) = pin.up(1) {
                            row_clear_wrap(up);
                        }
                    }
                }

                // "Subsequent text is a prompt string."
                let kind = cmd.prompt_kind().unwrap_or(crate::osc::PromptKind::Initial);
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Prompt(kind));

                // Kitty extension: the shell may not be capable of redraw.
                if let Some(v) = cmd.redraw() {
                    self.flags.shell_redraws_prompt = v;
                }

                // Handle click_events as priority over cl.
                use crate::screen::semantic::SemanticClick;
                if let Some(v) = cmd.click_events() {
                    self.screen_mut().semantic_prompt.click = SemanticClick::ClickEvents(v);
                } else if let Some(v) = cmd.cl() {
                    self.screen_mut().semantic_prompt.click = SemanticClick::Cl(v);
                }
            }

            A::NewCommand => {
                // Same as `A` for our purposes (no explicit command tracking).
                self.semantic_prompt(&crate::osc::SemanticPrompt {
                    action: A::FreshLineNewPrompt,
                    options_unvalidated: cmd.options_unvalidated.clone(),
                });
            }

            A::PromptStart => {
                let kind = cmd.prompt_kind().unwrap_or(crate::osc::PromptKind::Initial);
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Prompt(kind));
            }

            A::EndPromptStartInput => {
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Input { clear_eol: false });
            }

            A::EndPromptStartInputTerminateEol => {
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Input { clear_eol: true });
            }

            A::EndInputStartOutput => {
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Output);

                // fish heuristic: if the current row is a prompt and we're at
                // col 0, assume we're overwriting the prompt.
                let screen = self.screen_mut();
                let at_col0 = screen.cursor.x == 0;
                let row_is_prompt = unsafe {
                    (*screen.cursor.page_row).semantic_prompt() != crate::page::SemanticPrompt::None
                };
                if row_is_prompt && at_col0 {
                    unsafe {
                        (*screen.cursor.page_row)
                            .set_semantic_prompt(crate::page::SemanticPrompt::None);
                    }
                }
            }

            A::EndCommand => {
                self.screen_mut()
                    .cursor_set_semantic_content(SemanticContentSet::Output);
            }
        }
    }

    /// OSC 133;L. Port of `semanticPromptFreshLine`.
    fn semantic_prompt_fresh_line(&mut self) {
        let left_margin = if self.screen().cursor.x < self.scrolling_region.left {
            0
        } else {
            self.scrolling_region.left
        };

        if self.screen().cursor.x == left_margin {
            return;
        }

        self.carriage_return();
        self.index();
    }

    /// Returns true if the cursor is currently at a prompt. Port of
    /// `cursorIsAtPrompt`.
    pub fn cursor_is_at_prompt(&self) -> bool {
        // On the alternate screen we're never at a prompt.
        if self.screens.active_key() == ScreenKey::Alternate {
            return false;
        }

        let cursor = &self.screen().cursor;
        if unsafe { (*cursor.page_row).semantic_prompt() != crate::page::SemanticPrompt::None } {
            return true;
        }

        matches!(
            cursor.semantic_content,
            crate::page::SemanticContent::Input | crate::page::SemanticContent::Prompt
        )
    }

    /// The XTQMODKEYS report for modifyOtherKeys, formatted as an XTMODKEYS
    /// control: `>4;Pv m`. The default encoder already emits the numeric form for
    /// ambiguous keys (mode 1), so this never reports 0. Port of
    /// `modifyOtherKeysReport`.
    pub fn modify_other_keys_report(&self) -> String {
        let pv = if self.flags.modify_other_keys_2 { 2 } else { 1 };
        format!(">4;{pv}m")
    }

    // ---- DECRQSS (printAttributes) ------------------------------------------

    /// DECRQSS SGR-request reply body. Port of `printAttributes`: returns the
    /// numeric SGR parameter string (the part between `\eP1$r` and `m\e\\`)
    /// describing the current cursor style. Always starts with `0`
    /// (see <https://vt100.net/docs/vt510-rm/DECRPSS>).
    pub fn print_attributes(&self) -> String {
        use crate::page::style::{Color, Underline};
        use std::fmt::Write;

        let pen = self.screen().cursor.style;
        // The SGR response always starts with a 0.
        let mut out = String::from("0");

        if pen.flags.bold {
            out.push_str(";1");
        }
        if pen.flags.faint {
            out.push_str(";2");
        }
        if pen.flags.italic {
            out.push_str(";3");
        }
        if pen.flags.underline != Underline::None {
            // Underline styles other than single are kept.
            match pen.flags.underline {
                Underline::Single => out.push_str(";4"),
                style => {
                    let _ = write!(out, ";4:{}", style as u8);
                }
            }
        }
        if pen.flags.overline {
            out.push_str(";53");
        }
        if pen.flags.blink {
            out.push_str(";5");
        }
        if pen.flags.inverse {
            out.push_str(";7");
        }
        if pen.flags.invisible {
            out.push_str(";8");
        }
        if pen.flags.strikethrough {
            out.push_str(";9");
        }

        match pen.fg_color {
            Color::None => {}
            Color::Palette(idx) if idx >= 16 => {
                let _ = write!(out, ";38:5:{idx}");
            }
            Color::Palette(idx) if idx >= 8 => {
                let _ = write!(out, ";9{}", idx - 8);
            }
            Color::Palette(idx) => {
                let _ = write!(out, ";3{idx}");
            }
            Color::Rgb(rgb) => {
                let _ = write!(out, ";38:2::{}:{}:{}", rgb.r, rgb.g, rgb.b);
            }
        }
        match pen.bg_color {
            Color::None => {}
            Color::Palette(idx) if idx >= 16 => {
                let _ = write!(out, ";48:5:{idx}");
            }
            Color::Palette(idx) if idx >= 8 => {
                let _ = write!(out, ";10{}", idx - 8);
            }
            Color::Palette(idx) => {
                let _ = write!(out, ";4{idx}");
            }
            Color::Rgb(rgb) => {
                let _ = write!(out, ";48:2::{}:{}:{}", rgb.r, rgb.g, rgb.b);
            }
        }

        out
    }
}

/// The row at `pin` no longer soft-wraps onto the row below. This is
/// `Screen::cursor_reset_wrap` for any row, without the next row's half: see
/// [`row_clear_wrap_continuation`]. Port of `rowClearWrap`.
///
/// # Safety
/// `pin` must be live.
unsafe fn row_clear_wrap(pin: Pin) {
    // SAFETY: the row, and its last cell, are live per the caller.
    unsafe {
        let (row, _) = pin.row_and_cell();
        if !(*row).wrap() {
            return;
        }
        (*row).set_wrap(false);
        (*row).set_dirty(true);

        // A spacer head only exists for a wide character that wrapped to the
        // next row, which is no longer the case.
        let page = pin.page();
        let cells = (*page).get_cells(row) as *mut Cell;
        let end = cells.add((*page).size.cols as usize - 1);
        if (*end).wide() == crate::page::Wide::SpacerHead {
            (*end).set_wide(crate::page::Wide::Narrow);
        }
    }
}

/// The row at `pin` no longer continues a soft wrap from the row above. Port of
/// `rowClearWrapContinuation`.
///
/// # Safety
/// `pin` must be live.
unsafe fn row_clear_wrap_continuation(pin: Pin) {
    // SAFETY: the row is live per the caller.
    unsafe {
        let (row, _) = pin.row_and_cell();
        if (*row).wrap_continuation() {
            (*row).set_wrap_continuation(false);
            (*row).set_dirty(true);
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_1_1;
#[cfg(test)]
mod tests_1_1_rows;
