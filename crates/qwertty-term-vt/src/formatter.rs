//! Serialize screen/terminal state back out as text, VT, or HTML.
//!
//! Port of `src/terminal/formatter.zig` (ghostty commit `2da015cd6`). See
//! `docs/analysis/formatter.md` for the full survey.
//!
//! This is the Rust mirror of the Zig **C-API formatter**
//! (`ghostty_formatter_terminal_*`) that `crates/vt-diff`'s
//! `ReferenceTerminal::raw_text` uses to produce its reference screen dump, so
//! the **plain** output is byte-for-byte the comparison currency.
//!
//! Unlike [`crate::snapshot`], which flattens each cell into an owned
//! `SnapshotCell`, the formatter needs the row-level `wrap`/`wrap_continuation`
//! flags and the per-cell `is_empty`/`has_styling`/`content_tag` distinctions,
//! so it walks the live `PageList` directly (read-only) like
//! [`crate::screen::Screen::dump_string`] does.
//!
//! The formatters mirror upstream's layers: a page formatter for the cells of one
//! page, joined by a page-list formatter, inside [`ScreenFormatter`] and
//! [`TerminalFormatter`], which add the state around the cells.

use crate::charsets::{Charset, CharsetState, Slots};
use crate::color::{Palette, Rgb};
use crate::modes::{Mode, ModeTag};
use crate::page::size::CellCountInt;
use crate::page::style::{Color, Style, Underline};
use crate::page::{Cell, ContentTag, Page, Wide, hyperlink};
use crate::pagelist::{Direction, Node, PageList, Pin};
use crate::point::{Coordinate, Tag};
use crate::screen::Screen;
use crate::screen::selection::Selection;
use crate::terminal::Terminal;

/// The output format. Port of `formatter.zig` `Format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Plain text. Newlines are `\n`.
    Plain,
    /// VT sequences preserving colors/styles. Newlines are `\r\n`.
    Vt,
    /// HTML with inline styles. Newlines are `\n`.
    Html,
}

/// A codepoint-range replacement. Port of `formatter.zig` `CodepointMap`.
#[derive(Debug, Clone)]
pub struct CodepointMap {
    /// Inclusive `[low, high]` codepoint range to replace.
    pub range: (u32, u32),
    /// The replacement.
    pub replacement: Replacement,
}

/// A `CodepointMap` replacement value.
#[derive(Debug, Clone)]
pub enum Replacement {
    /// Replace with a single codepoint.
    Codepoint(char),
    /// Replace with a UTF-8 string.
    Str(String),
}

/// Common encoding options. Port of `formatter.zig` `Options`. The default is
/// plain text with `trim` on, like upstream.
#[derive(Debug, Clone)]
pub struct Options {
    /// The format to emit.
    pub emit: FormatOpt,
    /// Whether to unwrap soft-wrapped lines.
    pub unwrap: bool,
    /// Trim trailing whitespace on rows that have other text. Trailing blank rows
    /// are always trimmed, except in VT output without trimming, where they are
    /// part of the layout.
    pub trim: bool,
    /// Ordered replacement ranges; the **last** matching range wins.
    pub codepoint_map: Vec<CodepointMap>,
    /// Screen background color (VT: OSC 11; HTML: wrapper `background-color`).
    pub background: Option<Rgb>,
    /// Screen foreground color (VT: OSC 10; HTML: wrapper `color`).
    pub foreground: Option<Rgb>,
    /// If set, styled formats emit palette colors as concrete RGB.
    pub palette: Option<Palette>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            emit: FormatOpt::default(),
            unwrap: false,
            trim: true,
            codepoint_map: Vec::new(),
            background: None,
            foreground: None,
            palette: None,
        }
    }
}

/// The format to emit. Plain by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatOpt(pub Format);

impl Default for FormatOpt {
    fn default() -> Self {
        FormatOpt(Format::Plain)
    }
}

impl Options {
    /// `Options.plain` preset: plain text, trim on.
    pub fn plain() -> Self {
        Options {
            emit: FormatOpt(Format::Plain),
            ..Default::default()
        }
    }

    /// `Options.vt` preset.
    pub fn vt() -> Self {
        Options {
            emit: FormatOpt(Format::Vt),
            ..Default::default()
        }
    }

    /// `Options.html` preset.
    pub fn html() -> Self {
        Options {
            emit: FormatOpt(Format::Html),
            ..Default::default()
        }
    }

    fn format(&self) -> Format {
        self.emit.0
    }
}

/// Screen-level extra state to re-emit (VT only). Port of
/// `ScreenFormatter.Extra`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScreenExtra {
    /// Emit cursor position via CUP.
    pub cursor: bool,
    /// Emit the cursor's active SGR style.
    pub style: bool,
    /// Emit the active OSC8 hyperlink.
    pub hyperlink: bool,
    /// Emit DECSCA protection mode.
    pub protection: bool,
    /// Emit kitty-keyboard flags.
    pub kitty_keyboard: bool,
    /// Emit charset designations/invocations.
    pub charsets: bool,
}

impl ScreenExtra {
    /// `Extra.none`.
    pub fn none() -> Self {
        Self::default()
    }

    /// `Extra.styles`: style + hyperlink only.
    pub fn styles() -> Self {
        ScreenExtra {
            style: true,
            hyperlink: true,
            ..Default::default()
        }
    }

    /// `Extra.all`.
    pub fn all() -> Self {
        ScreenExtra {
            cursor: true,
            style: true,
            hyperlink: true,
            protection: true,
            kitty_keyboard: true,
            charsets: true,
        }
    }

    fn is_set(self) -> bool {
        self.cursor
            || self.style
            || self.hyperlink
            || self.protection
            || self.kitty_keyboard
            || self.charsets
    }
}

/// Terminal-level extra state to re-emit (VT only). Port of
/// `TerminalFormatter.Extra`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalExtra {
    /// Emit the palette via OSC 4.
    pub palette: bool,
    /// Emit modes that differ from defaults.
    pub modes: bool,
    /// Emit scrolling region via DECSTBM/DECSLRM.
    pub scrolling_region: bool,
    /// Emit tabstops via HTS.
    pub tabstops: bool,
    /// Emit pwd via OSC 7.
    pub pwd: bool,
    /// Emit keyboard modes (modifyOtherKeys).
    pub keyboard: bool,
    /// The screen-level extras.
    pub screen: ScreenExtra,
}

impl TerminalExtra {
    /// `Extra.none`.
    pub fn none() -> Self {
        Self::default()
    }

    /// `Extra.styles`: palette + screen styles.
    pub fn styles() -> Self {
        TerminalExtra {
            palette: true,
            screen: ScreenExtra::styles(),
            ..Default::default()
        }
    }

    /// `Extra.all`.
    pub fn all() -> Self {
        TerminalExtra {
            palette: true,
            modes: true,
            scrolling_region: true,
            tabstops: true,
            pwd: true,
            keyboard: true,
            screen: ScreenExtra::all(),
        }
    }
}

/// What content to emit. Port of `ScreenFormatter.Content`.
#[derive(Debug, Clone, Copy, Default)]
pub enum Content {
    /// The whole screen (scrollback + active). Port of `.selection = null`.
    #[default]
    All,
    /// Only the selected cells, inclusive on both ends. A selection that is not on the formatted
    /// screen has no cells.
    Selection(Selection),
    /// No content, only extra state. Port of `.none`.
    None,
}

// ===========================================================================
// Output and the byte -> pin map
// ===========================================================================

/// Maps byte positions in formatted output to page-list pins. Port of
/// `formatter.zig` `PinMap.Map`.
///
/// Stored as an x/y per byte plus a short table of which page covers which
/// bytes, since there are only ever a handful of pages.
#[derive(Debug, Clone, Default)]
pub struct PinMap {
    points: Vec<Coordinate>,
    /// `(offset, node)`: the page covering bytes from `offset` to the next entry.
    nodes: Vec<(usize, *mut Node)>,
}

impl PinMap {
    /// The number of bytes mapped.
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// True if no bytes are mapped.
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// The pin that the byte at `offset` came from.
    pub fn get(&self, offset: usize) -> Option<Pin> {
        let coord = *self.points.get(offset)?;
        let run = self.nodes.partition_point(|&(start, _)| start <= offset);
        let (_, node) = *self.nodes.get(run.checked_sub(1)?)?;
        Some(Pin::with(node, coord.y as CellCountInt, coord.x))
    }

    fn last(&self) -> Option<Pin> {
        self.get(self.len().checked_sub(1)?)
    }

    /// Attribute all bytes appended from here on to `node`.
    fn set_node(&mut self, node: *mut Node) {
        if self.nodes.last().is_none_or(|&(_, last)| last != node) {
            self.nodes.push((self.points.len(), node));
        }
    }
}

/// Formatted bytes, optionally with the pin each byte came from.
///
/// This is bytes rather than a `String` because OSC 8 URIs and the working
/// directory are whatever the program sent.
#[derive(Debug, Clone, Default)]
pub struct Output {
    bytes: Vec<u8>,
    pin_map: Option<PinMap>,
    /// Some of the bytes that a program sent aren't UTF-8. All other text is encoded here.
    invalid_utf8: bool,
}

impl Output {
    /// Collect only bytes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Collect bytes and the pin each one came from, which is slower.
    pub fn with_pin_map() -> Self {
        Output {
            bytes: Vec::new(),
            pin_map: Some(PinMap::default()),
            invalid_utf8: false,
        }
    }

    /// The formatted bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The pin of each byte, if this output collects them.
    pub fn pin_map(&self) -> Option<&PinMap> {
        self.pin_map.as_ref()
    }

    /// The formatted bytes, without the pin map.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn into_string(self) -> String {
        if self.invalid_utf8 {
            return String::from_utf8_lossy(&self.bytes).into_owned();
        }
        debug_assert!(std::str::from_utf8(&self.bytes).is_ok());
        // SAFETY: `write_codepoint` and `write_text` only write whole characters, `emit!` writes
        // strings, and the literals are ASCII. Everything else goes through `put_raw`, which found
        // no invalid bytes. Checking all of it again takes a third of the time for wide text.
        unsafe { String::from_utf8_unchecked(self.bytes) }
    }

    /// Write bytes that a program sent, which can be anything.
    fn put_raw(&mut self, bytes: &[u8]) {
        self.invalid_utf8 |= std::str::from_utf8(bytes).is_err();
        self.bytes.extend_from_slice(bytes);
    }

    /// Map every byte written since the last mapped one to `pin`.
    fn map_rest_to_pin(&mut self, pin: impl FnOnce(&PinMap) -> Pin) {
        let len = self.bytes.len();
        if let Some(map) = &mut self.pin_map
            && map.points.len() < len
        {
            let pin = pin(map);
            map.set_node(pin.node);
            map.points
                .resize(len, Coordinate::new(pin.x, u32::from(pin.y)));
        }
    }

    /// Map every byte written since the last mapped one to a coordinate in the
    /// current page.
    #[inline]
    fn map_rest(&mut self, x: usize, y: usize) {
        if let Some(map) = &mut self.pin_map {
            map.points.resize(
                self.bytes.len(),
                Coordinate::new(x as CellCountInt, y as u32),
            );
        }
    }

    /// Write bytes that belong to the same cell as the byte before them.
    fn put_like_last(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if let Some(map) = &mut self.pin_map {
            let last = *map.points.last().expect("closes something already open");
            map.points.resize(self.bytes.len(), last);
        }
    }
}

/// `write!` into a `Vec<u8>`, which cannot fail.
macro_rules! emit {
    ($out:expr, $($arg:tt)*) => {
        std::io::Write::write_fmt(&mut $out, format_args!($($arg)*)).expect("writing to a Vec")
    };
}

// ===========================================================================
// Page formatter
// ===========================================================================

/// Blank rows and cells not yet written, carried from one page to the next.
/// Port of `PageFormatter.TrailingState`.
#[derive(Debug, Clone, Copy, Default)]
struct TrailingState {
    rows: usize,
    cells: usize,
}

const PLAIN: u8 = 0;
const VT: u8 = 1;
const HTML: u8 = 2;

/// Marks a current style that has no interned id, such as the one made up for a
/// cell that only has a background.
const NO_STYLE_ID: u32 = u32::MAX;

/// Formats part of one page. Port of `PageFormatter`.
struct PageFormatter<'a> {
    page: &'a Page,
    opts: &'a Options,
    /// Inclusive bounds. `start_x` applies to the first row and `end_x` to the
    /// last, or both to every row if `rectangle`.
    start_x: usize,
    start_y: usize,
    end_x: Option<usize>,
    end_y: Option<usize>,
    rectangle: bool,
    trailing_state: Option<TrailingState>,
}

impl<'a> PageFormatter<'a> {
    fn new(page: &'a Page, opts: &'a Options) -> Self {
        PageFormatter {
            page,
            opts,
            start_x: 0,
            start_y: 0,
            end_x: None,
            end_y: None,
            rectangle: false,
            trailing_state: None,
        }
    }

    /// Port of `formatWithState`. The format is a const parameter so the
    /// per-cell loop has no dispatch on it.
    fn format(&self, out: &mut Output) -> TrailingState {
        match self.opts.format() {
            Format::Plain => self.format_as::<PLAIN>(out),
            Format::Vt => self.format_as::<VT>(out),
            Format::Html => self.format_as::<HTML>(out),
        }
    }

    fn format_as<const EMIT: u8>(&self, out: &mut Output) -> TrailingState {
        let styled = EMIT != PLAIN;
        let mut blank = match self.trailing_state {
            // Only continue the prior page when starting at the beginning.
            Some(state) if self.start_y == 0 && self.start_x == 0 => state,
            _ => TrailingState::default(),
        };

        let cols = self.page.size.cols as usize;
        let rows = self.page.size.rows as usize;
        let (start_x, start_y) = (self.start_x, self.start_y);
        if start_x >= cols || start_y >= rows {
            return blank;
        }
        let end_x = self.end_x.unwrap_or(cols - 1).min(cols - 1);
        let end_y = self.end_y.unwrap_or(rows - 1);
        if start_y > end_y {
            return blank;
        }
        let end_y = end_y.min(rows - 1);
        if start_y == end_y && start_x > end_x {
            return blank;
        }

        let map_base = out.pin_map.as_ref().map_or(0, PinMap::len);
        self.write_header::<EMIT>(out);

        let mut style = Style::default();
        let mut style_id: u32 = 0;
        let mut link: Option<hyperlink::Id> = None;
        let page_links = self.page.hyperlink_count() > 0;
        let no_codepoint_map = self.opts.codepoint_map.is_empty();

        for y in start_y..=end_y {
            // SAFETY: `y` is in bounds, and nothing mutates the page while it is
            // borrowed by `self`.
            let (row, cells) = unsafe {
                let row = self.page.get_row(y);
                let cells = self.page.get_cells(row).cast::<Cell>();
                (*row, std::slice::from_raw_parts(cells, cols))
            };

            let row_end_x = if self.rectangle || y == end_y {
                end_x + 1
            } else {
                cols
            };
            let row_start_x = if start_x > 0 && (self.rectangle || y == start_y) {
                match cells[start_x].wide() {
                    // Include the prior cell to get the full wide character.
                    Wide::SpacerTail => start_x - 1,
                    Wide::SpacerHead => continue,
                    Wide::Narrow | Wide::Wide => start_x,
                }
            } else {
                0
            };
            let cells = &cells[row_start_x..row_end_x];

            // In VT a row of cells that only carry a background isn't blank,
            // since dropping it would lose the color.
            if !Cell::has_text_any(cells) && !(EMIT == VT && has_background_any(cells)) {
                blank.rows += 1;
                continue;
            }

            if blank.rows > 0 {
                // Reset first, so a background doesn't bleed into the next line.
                if !style.is_default() {
                    self.close_style::<EMIT>(out);
                    style = Style::default();
                    style_id = 0;
                }
                self.write_newlines::<EMIT>(out, blank.rows, map_base);
                blank.rows = 0;
            }

            if !row.wrap() || !self.opts.unwrap {
                blank.rows += 1;
            }
            if !row.wrap_continuation() || !self.opts.unwrap {
                blank.cells = 0;
            }

            let mut i = 0;
            while i < cells.len() {
                // Fast path: a run of cells with the current style and link.
                // Blanks carried over from a wrapped row can't be stepped over
                // in VT, so there it only starts with blanks on this row.
                if no_codepoint_map
                    && !(styled && style_id == NO_STYLE_ID)
                    && !(EMIT == VT && blank.cells > i)
                {
                    let run = Run {
                        cells: &cells[i..],
                        x: row_start_x + i,
                        y,
                        style_id,
                        link,
                    };
                    let consumed = if styled && page_links {
                        self.write_run::<EMIT, true>(out, run, &mut blank.cells)
                    } else {
                        self.write_run::<EMIT, false>(out, run, &mut blank.cells)
                    };
                    if consumed > 0 {
                        i += consumed;
                        continue;
                    }
                }

                let cell = &cells[i];
                let x = row_start_x + i;
                let cell_i = i;
                i += 1;

                if matches!(cell.wide(), Wide::SpacerHead | Wide::SpacerTail) {
                    continue;
                }

                // Only turn blanks into output if something follows them.
                let has_style = styled && (!cell.is_empty() || cell.has_styling());
                if !has_style
                    && (!cell.has_text() || (cell.codepoint() == u32::from(' ') && self.opts.trim))
                {
                    blank.cells += 1;
                    continue;
                }

                if EMIT == VT && blank.cells > 0 {
                    if blank.cells <= cell_i {
                        // Spaces would turn the blanks into text, in the style
                        // of the text before them.
                        write_blank_step(out, blank.cells, x, y);
                        blank.cells = 0;
                    } else if !style.is_default() {
                        // CUF stops at the end of the row, so these are written
                        // as spaces, without the style before them.
                        self.close_style::<EMIT>(out);
                        style = Style::default();
                        style_id = 0;
                    }
                }
                if blank.cells > 0 {
                    if EMIT == VT && link.take().is_some() {
                        self.close_link::<EMIT>(out);
                    }
                    self.write_blank_spaces(out, blank.cells, x, y);
                    blank.cells = 0;
                }

                if styled {
                    self.switch_style::<EMIT>(out, cell, x, y, &mut style, &mut style_id);
                    if page_links {
                        self.switch_link::<EMIT>(out, cell, x, y, &mut link);
                    }
                }

                match cell.content_tag() {
                    ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
                        self.write_cell::<EMIT>(&mut out.bytes, cell);
                    }
                    ContentTag::BgColorPalette | ContentTag::BgColorRgb if EMIT == VT => {
                        // Erasing with the background set leaves empty cells
                        // carrying it, where a space would be text. The style is
                        // already the background.
                        let run = 1 + cells[i..]
                            .iter()
                            .take_while(|next| same_background(cell, next))
                            .count();
                        emit!(out.bytes, "\x1b[{run}X\x1b[{run}C");
                        i += run - 1;
                    }
                    ContentTag::BgColorPalette | ContentTag::BgColorRgb => out.bytes.push(b' '),
                }
                out.map_rest(x, y);
            }
        }

        if !style.is_default() {
            self.close_style::<EMIT>(out);
        }
        if link.is_some() {
            self.close_link::<EMIT>(out);
        }
        if EMIT == HTML {
            out.put_like_last(b"</div>");
            // Closing the div makes a newline in the rendered output.
            blank.rows = blank.rows.saturating_sub(1);
        }
        blank
    }

    fn write_header<const EMIT: u8>(&self, out: &mut Output) {
        let (fg, bg) = (self.opts.foreground, self.opts.background);
        match EMIT {
            VT => {
                for (code, color) in [(10, fg), (11, bg)] {
                    if let Some(Rgb { r, g, b }) = color {
                        emit!(out.bytes, "\x1b]{code};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\");
                    }
                }
            }
            HTML => {
                out.bytes
                    .extend_from_slice(b"<div style=\"font-family: monospace; white-space: pre;");
                for (property, color) in [("background-color", bg), ("color", fg)] {
                    if let Some(Rgb { r, g, b }) = color {
                        emit!(out.bytes, "{property}: #{r:02x}{g:02x}{b:02x};");
                    }
                }
                out.bytes.extend_from_slice(b"\">");
            }
            _ => {}
        }
        out.map_rest(0, 0);
    }

    /// Write `count` newlines. Each maps to the row it ends.
    fn write_newlines<const EMIT: u8>(&self, out: &mut Output, count: usize, map_base: usize) {
        // VT needs the `\r` because in a raw pty `\n` alone keeps the column.
        let newline: &[u8] = if EMIT == VT { b"\r\n" } else { b"\n" };
        // Continuing from another page maps to the first row of this one.
        let start = out
            .pin_map
            .as_ref()
            .and_then(|map| map.points[map_base..].last().copied())
            .unwrap_or_default();
        for i in 0..count {
            out.bytes.extend_from_slice(newline);
            let x = if i == 0 { start.x as usize } else { 0 };
            out.map_rest(x, start.y as usize + i);
        }
    }

    /// Write blanks before the cell at (x, y) as spaces. They can start on an
    /// earlier row when unwrapping, so their coordinates walk backwards. Port of
    /// `appendBlankPoints`.
    fn write_blank_spaces(&self, out: &mut Output, count: usize, x: usize, y: usize) {
        out.bytes.resize(out.bytes.len() + count, b' ');
        let Some(map) = &mut out.pin_map else {
            return;
        };
        let (mut x, mut y) = (x, y);
        for _ in 0..count {
            if x > 0 {
                x -= 1;
            } else if y > 0 {
                y -= 1;
                x = self.page.size.cols as usize - 1;
            }
            map.points
                .push(Coordinate::new(x as CellCountInt, y as u32));
        }
    }

    /// Write cells until one needs a style or link change, returning how many
    /// were consumed. Zero means the first cell needs the slow path. Port of
    /// `writeCellRun`.
    fn write_run<const EMIT: u8, const LINKS: bool>(
        &self,
        out: &mut Output,
        run: Run<'_>,
        blank_cells: &mut usize,
    ) -> usize {
        let styled = EMIT != PLAIN;
        let mut pending = *blank_cells;
        let mut consumed = run.cells.len();
        out.bytes.reserve(run.cells.len());

        // Most cells are text in the current style. Only the others need the checks below.
        let fast = EMIT != HTML && out.pin_map.is_none() && !(LINKS && run.link.is_some());
        let fast_style = styled.then_some(run.style_id);
        let spaces = styled || !self.opts.trim;

        let mut next = 0;
        while next < run.cells.len() {
            if fast && pending == 0 {
                next += write_text(&mut out.bytes, &run.cells[next..], fast_style, spaces);
                if next == run.cells.len() {
                    break;
                }
            }
            let i = next;
            let cell = &run.cells[i];
            next += 1;

            if matches!(cell.wide(), Wide::SpacerHead | Wide::SpacerTail) {
                continue;
            }
            let tag = cell.content_tag();
            if matches!(tag, ContentTag::BgColorPalette | ContentTag::BgColorRgb)
                || (styled && u32::from(cell.style_id()) != run.style_id)
            {
                consumed = i;
                break;
            }

            let cp = cell.codepoint();
            let is_blank = if styled {
                // Anything but an unstyled empty cell is written, including
                // spaces, so that styling is preserved.
                cp == 0 && cell.wide() == Wide::Narrow && run.style_id == 0
            } else {
                cp == 0 || (cp == u32::from(' ') && self.opts.trim)
            };
            if is_blank {
                pending += 1;
                continue;
            }

            if LINKS {
                let link = if cell.hyperlink() {
                    // SAFETY: the cell is in this page.
                    unsafe { self.page.lookup_hyperlink(cell) }
                } else {
                    None
                };
                if link != run.link {
                    consumed = i;
                    break;
                }
            }

            let x = run.x + i;
            if pending > 0 {
                if EMIT == VT {
                    write_blank_step(out, pending, x, run.y);
                } else {
                    self.write_blank_spaces(out, pending, x, run.y);
                }
                pending = 0;
            }

            if cp == 0 {
                out.bytes.push(b' ');
            } else {
                write_codepoint::<EMIT>(&mut out.bytes, cp);
                if tag == ContentTag::CodepointGrapheme {
                    for &cp in self.grapheme(cell) {
                        write_codepoint::<EMIT>(&mut out.bytes, cp);
                    }
                }
            }
            out.map_rest(x, run.y);
        }

        *blank_cells = pending;
        consumed
    }

    /// The codepoints of a cell's grapheme after the first.
    fn grapheme(&self, cell: &Cell) -> &[u32] {
        // SAFETY: the cell is in this page, which stays borrowed.
        unsafe { self.page.lookup_grapheme(cell).map_or(&[], |cps| &*cps) }
    }

    /// Port of `writeCell`.
    fn write_cell<const EMIT: u8>(&self, out: &mut Vec<u8>, cell: &Cell) {
        // An empty cell is written as a space that isn't replaced by anything,
        // because it isn't really a space.
        if !cell.has_text() {
            out.push(b' ');
            return;
        }
        self.write_replaced::<EMIT>(out, cell.codepoint());
        if cell.content_tag() == ContentTag::CodepointGrapheme {
            for &cp in self.grapheme(cell) {
                self.write_replaced::<EMIT>(out, cp);
            }
        }
    }

    /// Write a codepoint through the codepoint map, where the last matching
    /// range wins. Port of `writeCodepointWithReplacement`.
    fn write_replaced<const EMIT: u8>(&self, out: &mut Vec<u8>, cp: u32) {
        let entry = self
            .opts
            .codepoint_map
            .iter()
            .rev()
            .find(|entry| (entry.range.0..=entry.range.1).contains(&cp));
        match entry.map(|entry| &entry.replacement) {
            None => write_codepoint::<EMIT>(out, cp),
            Some(Replacement::Codepoint(c)) => write_codepoint::<EMIT>(out, u32::from(*c)),
            Some(Replacement::Str(s)) => {
                for c in s.chars() {
                    write_codepoint::<EMIT>(out, u32::from(c));
                }
            }
        }
    }

    /// Emit the change from `style` to the style of `cell`, if any.
    fn switch_style<const EMIT: u8>(
        &self,
        out: &mut Output,
        cell: &Cell,
        x: usize,
        y: usize,
        style: &mut Style,
        style_id: &mut u32,
    ) {
        let (cell_style, cell_style_id) = match cell.content_tag() {
            ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
                // Styles are interned per page, so the same id is the same style.
                let id = u32::from(cell.style_id());
                if id == *style_id {
                    return;
                }
                let cell_style = if cell.has_styling() {
                    // SAFETY: the cell is in this page, so its style is live.
                    unsafe { *self.page.style_by_id(cell.style_id()) }
                } else {
                    Style::default()
                };
                (cell_style, id)
            }
            ContentTag::BgColorPalette => (
                Style {
                    bg_color: Color::Palette(cell.color_palette()),
                    ..Default::default()
                },
                NO_STYLE_ID,
            ),
            ContentTag::BgColorRgb => {
                let (r, g, b) = cell.color_rgb();
                (
                    Style {
                        bg_color: Color::Rgb(Rgb { r, g, b }),
                        ..Default::default()
                    },
                    NO_STYLE_ID,
                )
            }
        };
        *style_id = cell_style_id;
        if cell_style == *style {
            return;
        }

        // A VT style starts with its own reset, so it only needs closing when
        // the next style is the default.
        if !style.is_default() && (EMIT == HTML || cell_style.is_default()) {
            self.close_style::<EMIT>(out);
        }
        *style = cell_style;
        if cell_style.is_default() {
            return;
        }

        let palette = self.opts.palette.as_ref();
        if EMIT == VT {
            write_style_vt(&mut out.bytes, style, palette);
        } else {
            out.bytes
                .extend_from_slice(b"<div style=\"display: inline;");
            write_style_html(&mut out.bytes, style, palette);
            out.bytes.extend_from_slice(b"\">");
        }
        out.map_rest(x, y);
    }

    fn close_style<const EMIT: u8>(&self, out: &mut Output) {
        out.put_like_last(if EMIT == VT { b"\x1b[0m" } else { b"</div>" });
    }

    /// Emit the change from the open hyperlink to that of `cell`, if any.
    fn switch_link<const EMIT: u8>(
        &self,
        out: &mut Output,
        cell: &Cell,
        x: usize,
        y: usize,
        link: &mut Option<hyperlink::Id>,
    ) {
        let cell_link = if cell.hyperlink() {
            // SAFETY: the cell is in this page.
            unsafe { self.page.lookup_hyperlink(cell) }
        } else {
            None
        };
        if *link == cell_link {
            return;
        }

        // In VT, opening a hyperlink replaces the open one.
        if link.is_some() && (EMIT == HTML || cell_link.is_none()) {
            self.close_link::<EMIT>(out);
        }
        *link = cell_link;
        let Some(id) = cell_link else {
            return;
        };

        // SAFETY: the id came from a cell of this page, so its entry and the
        // strings it points to are live in the page's memory.
        let (entry_id, uri) = unsafe {
            let entry = &*self.page.hyperlink_set_get(id);
            let base = self.page.memory();
            let entry_id = match entry.id {
                hyperlink::EntryId::Explicit(id) => Some(id.slice(base)),
                hyperlink::EntryId::Implicit(_) => None,
            };
            (entry_id, entry.uri.slice(base))
        };
        if EMIT == VT {
            write_link_vt(out, entry_id, uri);
        } else {
            write_link_html(&mut out.bytes, uri);
        }
        out.map_rest(x, y);
    }

    fn close_link<const EMIT: u8>(&self, out: &mut Output) {
        out.put_like_last(if EMIT == VT {
            b"\x1b]8;;\x1b\\"
        } else {
            b"</a>"
        });
    }
}

/// The input of [`PageFormatter::write_run`]: cells of one row, where the first
/// is at (x, y), and the style and hyperlink that are currently open.
struct Run<'a> {
    cells: &'a [Cell],
    x: usize,
    y: usize,
    style_id: u32,
    link: Option<hyperlink::Id>,
}

/// Step over `count` blank cells (CUF) just before the cell at (x, y), all on
/// that row.
fn write_blank_step(out: &mut Output, count: usize, x: usize, y: usize) {
    emit!(out.bytes, "\x1b[{count}C");
    out.map_rest(x - count, y);
}

/// Whether any of the cells only carries a background color.
fn has_background_any(cells: &[Cell]) -> bool {
    cells.iter().any(|cell| {
        matches!(
            cell.content_tag(),
            ContentTag::BgColorPalette | ContentTag::BgColorRgb
        )
    })
}

/// Whether two cells both only carry the same background color.
fn same_background(a: &Cell, b: &Cell) -> bool {
    a.content_tag() == b.content_tag()
        && match a.content_tag() {
            ContentTag::BgColorPalette => a.color_palette() == b.color_palette(),
            ContentTag::BgColorRgb => a.color_rgb() == b.color_rgb(),
            ContentTag::Codepoint | ContentTag::CodepointGrapheme => false,
        }
}

/// Write cells for as long as they are visible text without a link or grapheme cluster, and have
/// this style if there is one. Spaces count if `spaces` is set. Returns how many cells that was.
fn write_text(out: &mut Vec<u8>, cells: &[Cell], style_id: Option<u32>, spaces: bool) -> usize {
    let first = u32::from(' ') + u32::from(!spaces);
    let (mask, expected) = Cell::plain_text_bits(style_id);
    out.reserve(cells.len() * 4);
    let mut len = out.len();
    let mut consumed = cells.len();
    for (i, cell) in cells.iter().enumerate() {
        if cell.cval() & mask != expected {
            consumed = i;
            break;
        }
        if cell.is_spacer() {
            continue;
        }
        let cp = cell.codepoint();
        if cp < first {
            consumed = i;
            break;
        }
        let c = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
        let mut bytes = [0; 4];
        let char_len = c.encode_utf8(&mut bytes).len();
        // SAFETY: there is room for 4 bytes for each cell, and `len` grew by at most that for each
        // one before.
        unsafe { out.as_mut_ptr().add(len).cast::<[u8; 4]>().write(bytes) };
        len += char_len;
    }
    // SAFETY: all bytes up to `len` were written.
    unsafe { out.set_len(len) };
    consumed
}

/// Port of `PageFormatter.writeCodepoint`.
#[inline]
fn write_codepoint<const EMIT: u8>(out: &mut Vec<u8>, cp: u32) {
    if EMIT == HTML {
        match cp {
            0x3c => out.extend_from_slice(b"&lt;"),
            0x3e => out.extend_from_slice(b"&gt;"),
            0x26 => out.extend_from_slice(b"&amp;"),
            0x22 => out.extend_from_slice(b"&quot;"),
            0x27 => out.extend_from_slice(b"&#39;"),
            0..0x80 => out.push(cp as u8),
            // Numeric entities don't depend on the encoding of the page this
            // partial HTML ends up in.
            _ => emit!(*out, "&#{cp};"),
        }
    } else if cp < 0x80 {
        out.push(cp as u8);
    } else {
        let c = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
        let mut bytes = [0; 4];
        let len = out.len() + c.encode_utf8(&mut bytes).len();
        // Copying a fixed size and cutting it is much faster than a call to `memcpy` for 2 to 4
        // bytes.
        out.extend_from_slice(&bytes);
        out.truncate(len);
    }
}

/// Write an OSC 8 sequence that opens a hyperlink.
fn write_link_vt(out: &mut Output, id: Option<&[u8]>, uri: &[u8]) {
    out.bytes.extend_from_slice(b"\x1b]8;");
    if let Some(id) = id {
        out.bytes.extend_from_slice(b"id=");
        out.put_raw(id);
    }
    out.bytes.push(b';');
    out.put_raw(uri);
    out.bytes.extend_from_slice(b"\x1b\\");
}

/// Write an `<a>` tag. A URI that isn't allowed as a link target is replaced by
/// `#`. Port of the HTML branch of `formatHyperlinkOpen`.
fn write_link_html(out: &mut Vec<u8>, uri: &[u8]) {
    if !html_href_allowed(uri) {
        out.extend_from_slice(b"<a href=\"#\">");
        return;
    }
    out.extend_from_slice(b"<a href=\"");
    for &byte in uri {
        if byte.is_ascii_graphic() {
            write_codepoint::<HTML>(out, u32::from(byte));
        } else {
            emit!(*out, "%{byte:02X}");
        }
    }
    out.extend_from_slice(b"\">");
}

/// Whether a URI from terminal output may be a link target in HTML. Other
/// schemes can run script or start an application when clicked. The match is
/// exact because browsers skip leading spaces and control characters before they
/// read the scheme. Port of `htmlHrefAllowed`.
fn html_href_allowed(uri: &[u8]) -> bool {
    [&b"http://"[..], b"https://", b"mailto:", b"file://"]
        .iter()
        .any(|prefix| {
            uri.get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
}

/// Port of `style.zig` `Style.VTFormatter`. Always leads with `\x1b[0m`; one
/// separate SGR per attribute (deliberately not combined).
fn write_style_vt(out: &mut Vec<u8>, style: &Style, palette: Option<&Palette>) {
    out.extend_from_slice(b"\x1b[0m");
    let f = &style.flags;
    if f.bold {
        out.extend_from_slice(b"\x1b[1m");
    }
    if f.faint {
        out.extend_from_slice(b"\x1b[2m");
    }
    if f.italic {
        out.extend_from_slice(b"\x1b[3m");
    }
    if f.blink {
        out.extend_from_slice(b"\x1b[5m");
    }
    if f.inverse {
        out.extend_from_slice(b"\x1b[7m");
    }
    if f.invisible {
        out.extend_from_slice(b"\x1b[8m");
    }
    if f.strikethrough {
        out.extend_from_slice(b"\x1b[9m");
    }
    if f.overline {
        out.extend_from_slice(b"\x1b[53m");
    }
    match f.underline {
        Underline::None => {}
        Underline::Single => out.extend_from_slice(b"\x1b[4m"),
        Underline::Double => out.extend_from_slice(b"\x1b[4:2m"),
        Underline::Curly => out.extend_from_slice(b"\x1b[4:3m"),
        Underline::Dotted => out.extend_from_slice(b"\x1b[4:4m"),
        Underline::Dashed => out.extend_from_slice(b"\x1b[4:5m"),
    }
    write_color_vt(out, 38, style.fg_color, palette);
    write_color_vt(out, 48, style.bg_color, palette);
    write_color_vt(out, 58, style.underline_color, palette);
}

fn write_color_vt(out: &mut Vec<u8>, prefix: u8, color: Color, palette: Option<&Palette>) {
    match color {
        Color::None => {}
        Color::Palette(idx) => {
            if let Some(p) = palette {
                let rgb = p[idx as usize];
                emit!(*out, "\x1b[{prefix};2;{};{};{}m", rgb.r, rgb.g, rgb.b);
            } else {
                emit!(*out, "\x1b[{prefix};5;{idx}m");
            }
        }
        Color::Rgb(rgb) => {
            emit!(*out, "\x1b[{prefix};2;{};{};{}m", rgb.r, rgb.g, rgb.b);
        }
    }
}

/// Port of `style.zig` `Style.HtmlFormatter`.
fn write_style_html(out: &mut Vec<u8>, style: &Style, palette: Option<&Palette>) {
    write_color_html(out, "color", style.fg_color, palette);
    write_color_html(out, "background-color", style.bg_color, palette);
    write_color_html(out, "text-decoration-color", style.underline_color, palette);

    let f = &style.flags;
    let has_line = f.underline != Underline::None || f.strikethrough || f.overline || f.blink;
    if has_line {
        out.extend_from_slice(b"text-decoration-line:");
        if f.underline != Underline::None {
            out.extend_from_slice(b" underline");
        }
        if f.strikethrough {
            out.extend_from_slice(b" line-through");
        }
        if f.overline {
            out.extend_from_slice(b" overline");
        }
        if f.blink {
            out.extend_from_slice(b" blink");
        }
        out.push(b';');
    }

    match f.underline {
        Underline::None => {}
        Underline::Single => out.extend_from_slice(b"text-decoration-style: solid;"),
        Underline::Double => out.extend_from_slice(b"text-decoration-style: double;"),
        Underline::Curly => out.extend_from_slice(b"text-decoration-style: wavy;"),
        Underline::Dotted => out.extend_from_slice(b"text-decoration-style: dotted;"),
        Underline::Dashed => out.extend_from_slice(b"text-decoration-style: dashed;"),
    }

    if f.bold {
        out.extend_from_slice(b"font-weight: bold;");
    }
    if f.italic {
        out.extend_from_slice(b"font-style: italic;");
    }
    if f.faint {
        out.extend_from_slice(b"opacity: 0.5;");
    }
    if f.invisible {
        out.extend_from_slice(b"visibility: hidden;");
    }
    if f.inverse {
        out.extend_from_slice(b"filter: invert(100%);");
    }
}

fn write_color_html(out: &mut Vec<u8>, property: &str, color: Color, palette: Option<&Palette>) {
    match color {
        Color::None => {}
        Color::Palette(idx) => {
            if let Some(p) = palette {
                let rgb = p[idx as usize];
                emit!(*out, "{property}: rgb({}, {}, {});", rgb.r, rgb.g, rgb.b);
            } else {
                emit!(*out, "{property}: var(--vt-palette-{idx});");
            }
        }
        Color::Rgb(rgb) => {
            emit!(*out, "{property}: rgb({}, {}, {});", rgb.r, rgb.g, rgb.b);
        }
    }
}

/// The unwrapped plain text of a page, and the cell each byte came from.
pub(crate) fn page_text(page: &Page) -> (Vec<u8>, Vec<Coordinate>) {
    let opts = Options {
        unwrap: true,
        ..Options::plain()
    };
    let mut out = Output::with_pin_map();
    PageFormatter::new(page, &opts).format(&mut out);
    let points = out.pin_map.map(|map| map.points).unwrap_or_default();
    (out.bytes, points)
}

// ===========================================================================
// Page list, screen and terminal formatters
// ===========================================================================

/// Format the cells from `tl` to `br`, inclusive and in order. Port of
/// `PageListFormatter.format`.
fn format_page_list(
    list: &PageList,
    opts: &Options,
    tl: Pin,
    mut br: Pin,
    rectangle: bool,
    out: &mut Output,
) {
    // SAFETY: both pins are in `list`, which is borrowed for this whole function,
    // so their nodes and every node between them stay live.
    unsafe {
        // If the end is a spacer head, move it onto the wrapped wide character,
        // which may be on another page.
        if opts.unwrap && !rectangle && (*br.row_and_cell().1).wide() == Wide::SpacerHead {
            br = br.right_wrap(1).unwrap_or(br);
        }

        let mut state: Option<TrailingState> = None;
        let mut chunks = tl.page_iterator(Direction::RightDown, Some(br));
        while let Some(chunk) = chunks.next() {
            let mut formatter = PageFormatter::new(list.node_data(chunk.node), opts);
            formatter.start_y = chunk.start as usize;
            formatter.end_y = Some(chunk.end as usize - 1);
            formatter.trailing_state = state;
            formatter.rectangle = rectangle;
            if rectangle || chunk.node == tl.node {
                formatter.start_x = tl.x as usize;
            }
            if rectangle || chunk.node == br.node {
                formatter.end_x = Some(br.x as usize);
            }
            if let Some(map) = &mut out.pin_map {
                map.set_node(chunk.node);
            }
            state = Some(formatter.format(out));
        }

        // VT without trimming keeps the blank rows at the end: they are part of
        // the layout, and a replay without them scrolls less, so the rows above
        // them end up too low on the screen.
        if opts.format() != Format::Vt || opts.trim {
            return;
        }
        // The last row needs no newline after it.
        let count = state.map_or(0, |state| state.rows).saturating_sub(1);
        for i in 0..count {
            out.bytes.extend_from_slice(b"\r\n");
            // Each newline maps to the row it ends, the first one to the end of
            // the last row with text.
            out.map_rest_to_pin(|map| {
                let mut row = br.up(count - i).unwrap_or(tl);
                if i == 0 {
                    return map.last().unwrap_or(row);
                }
                row.x = 0;
                row
            });
        }
    }
}

/// Formats one screen: its content, then the state in `extra` (VT only). Port of
/// `ScreenFormatter`.
#[derive(Clone, Copy)]
pub struct ScreenFormatter<'a> {
    screen: &'a Screen,
    opts: &'a Options,
    /// The content to include.
    pub content: Content,
    /// State to emit after the content.
    pub extra: ScreenExtra,
    /// The point the cursor position counts from: the top-left of the scrolling
    /// region when the output is replayed in origin mode.
    cursor_origin: (CellCountInt, CellCountInt),
    /// The column where a wrap is pending, if it isn't the last one.
    wrap_column: Option<CellCountInt>,
}

impl<'a> ScreenFormatter<'a> {
    /// Format the whole screen, with no extra state.
    pub fn new(screen: &'a Screen, opts: &'a Options) -> Self {
        ScreenFormatter {
            screen,
            opts,
            content: Content::All,
            extra: ScreenExtra::none(),
            cursor_origin: (0, 0),
            wrap_column: None,
        }
    }

    /// Append the formatted screen to `out`.
    pub fn format(&self, out: &mut Output) {
        let pages = &self.screen.pages;
        match self.content {
            Content::None => {}
            Content::All => {
                let tl = pages.get_top_left(Tag::Screen);
                let br = pages
                    .get_bottom_right(Tag::Screen)
                    .expect("a screen is never empty");
                format_page_list(pages, self.opts, tl, br, false, out);
            }
            Content::Selection(sel) => {
                // This is the only way in for a caller's pins.
                if let Some(sel) = sel.validated(pages) {
                    let (tl, br) = (sel.top_left(pages), sel.bottom_right(pages));
                    format_page_list(pages, self.opts, tl, br, sel.rectangle, out);
                }
            }
        }

        if self.opts.format() != Format::Vt || !self.extra.is_set() {
            return;
        }
        // The state comes after the content, which moves the cursor and changes
        // the style. None of it has a cell, so it maps to the last one.
        let pin_map = out.pin_map.take();
        self.write_extra(out);
        out.pin_map = pin_map;
        out.map_rest_to_pin(|map| {
            map.last()
                .unwrap_or_else(|| pages.get_top_left(Tag::Screen))
        });
    }

    fn write_extra(&self, out: &mut Output) {
        let cursor = &self.screen.cursor;

        // Restoring a pending wrap prints a cell, which uses and changes the
        // state below, so the cursor comes first.
        if self.extra.cursor {
            self.write_cursor(out);
        }
        if self.extra.style {
            write_style_vt(&mut out.bytes, &cursor.style, None);
        }
        if self.extra.hyperlink
            && let Some(link) = &cursor.hyperlink
        {
            write_link_vt(out, link.explicit_id(), &link.uri);
        }
        if self.extra.protection && cursor.protected {
            out.bytes.extend_from_slice(b"\x1b[1\"q");
        }
        if self.extra.kitty_keyboard {
            let flags = self.screen.kitty_keyboard.current().int();
            if flags != 0 {
                emit!(out.bytes, "\x1b[={flags};1u");
            }
        }
        if self.extra.charsets {
            write_charsets(&mut out.bytes, &self.screen.charset);
        }
    }

    fn write_cursor(&self, out: &mut Output) {
        let cursor = &self.screen.cursor;
        let (origin_x, origin_y) = self.cursor_origin;
        let row = cursor.y.saturating_sub(origin_y) + 1;

        let wrap_column = self
            .wrap_column
            .unwrap_or_else(|| self.screen.pages.cols() - 1);
        if !cursor.pending_wrap || cursor.x != wrap_column {
            let col = cursor.x.saturating_sub(origin_x) + 1;
            emit!(out.bytes, "\x1b[{row};{col}H");
            return;
        }

        // CUP resets a pending wrap, so print the last cell again to set it.
        // SAFETY: the cursor's cell and pin are kept valid by the screen.
        let (cell, pin) = unsafe { (*cursor.page_cell, *cursor.page_pin) };
        let is_tail = cell.wide() == Wide::SpacerTail;
        let start_x = cursor.x - CellCountInt::from(is_tail);
        let col = start_x.saturating_sub(origin_x) + 1;
        emit!(out.bytes, "\x1b[{row};{col}H");

        // A blank cell formats to nothing. Print a space to set the wrap, save
        // the cursor with it (DECSC), erase the space (ECH, which clears the
        // wrap) and restore the cursor (DECRC). This replaces the saved cursor,
        // which the formatter does not emit.
        if !is_tail && !cell.has_text() {
            out.bytes.extend_from_slice(b" \x1b7\x1b[X\x1b8");
            return;
        }

        // SAFETY: the cursor's pin is in this screen's page list.
        let page = unsafe { self.screen.pages.node_data(pin.node) };
        let mut formatter = PageFormatter::new(page, self.opts);
        formatter.start_x = cursor.x as usize;
        formatter.end_x = Some(cursor.x as usize);
        formatter.start_y = pin.y as usize;
        formatter.end_y = Some(pin.y as usize);
        formatter.format(out);
    }
}

/// Emit charset designations and GL/GR invocations that differ from the default.
fn write_charsets(out: &mut Vec<u8>, charset: &CharsetState) {
    for (slot, intermediate) in [
        (Slots::G0, b'('),
        (Slots::G1, b')'),
        (Slots::G2, b'*'),
        (Slots::G3, b'+'),
    ] {
        let designation = match charset.charsets.get(slot) {
            Charset::Utf8 => continue,
            Charset::Ascii => b'B',
            Charset::British => b'A',
            Charset::DecSpecial => b'0',
        };
        out.extend_from_slice(&[0x1b, intermediate, designation]);
    }
    out.extend_from_slice(match charset.gl {
        Slots::G0 => b"",
        Slots::G1 => b"\x0e",  // SO
        Slots::G2 => b"\x1bn", // LS2
        Slots::G3 => b"\x1bo", // LS3
    });
    out.extend_from_slice(match charset.gr {
        Slots::G0 | Slots::G2 => b"", // GR can't be G0
        Slots::G1 => b"\x1b~",        // LS1R
        Slots::G3 => b"\x1b|",        // LS3R
    });
}

/// Formats the active screen of a terminal and the terminal state in `extra`.
/// Port of `TerminalFormatter`.
#[derive(Clone, Copy)]
pub struct TerminalFormatter<'a> {
    terminal: &'a Terminal,
    opts: &'a Options,
    /// The content to include.
    pub content: Content,
    /// State to emit around the content.
    pub extra: TerminalExtra,
}

impl<'a> TerminalFormatter<'a> {
    /// Format the whole active screen, with [`TerminalExtra::styles`].
    pub fn new(terminal: &'a Terminal, opts: &'a Options) -> Self {
        TerminalFormatter {
            terminal,
            opts,
            content: Content::All,
            extra: TerminalExtra::styles(),
        }
    }

    /// Append the formatted terminal to `out`.
    pub fn format(&self, out: &mut Output) {
        let t = self.terminal;
        let extra = &self.extra;
        let vt = self.opts.format() == Format::Vt;
        let pages = &t.screen().pages;
        let top_left = |_: &PinMap| pages.get_top_left(Tag::Screen);

        if extra.palette {
            self.write_palette(&mut out.bytes);
        }
        if vt && extra.modes {
            for &mode in Mode::ALL {
                let current = t.modes.get(mode);
                if current != t.modes.default_value(mode) {
                    let tag = ModeTag::from_mode(mode);
                    let prefix = if tag.ansi { "" } else { "?" };
                    let suffix = if current { 'h' } else { 'l' };
                    emit!(out.bytes, "\x1b[{prefix}{}{suffix}", tag.value);
                }
            }
        }
        if vt && extra.tabstops {
            // Setting tab stops moves the cursor, so this comes before the
            // content, which starts at the top-left.
            out.bytes.extend_from_slice(b"\x1b[3g");
            for col in 0..t.cols as usize {
                if t.tabstops.get(col) {
                    emit!(out.bytes, "\x1b[{}G\x1bH", col + 1);
                }
            }
            out.bytes.extend_from_slice(b"\x1b[H");
        }
        out.map_rest_to_pin(top_left);

        let mut screen = ScreenFormatter::new(t.screen(), self.opts);
        screen.content = self.content;
        screen.format(out);

        let region = &t.scrolling_region;
        if vt {
            if extra.scrolling_region {
                if region.top != 0 || region.bottom != t.rows - 1 {
                    emit!(out.bytes, "\x1b[{};{}r", region.top + 1, region.bottom + 1);
                }
                if region.left != 0 || region.right != t.cols - 1 {
                    emit!(out.bytes, "\x1b[{};{}s", region.left + 1, region.right + 1);
                }
            }
            if extra.keyboard && t.flags.modify_other_keys_2 {
                out.bytes.extend_from_slice(b"\x1b[>4;2m");
            }
            if extra.pwd && !t.pwd.is_empty() {
                out.bytes.extend_from_slice(b"\x1b]7;");
                out.put_raw(&t.pwd);
                // 1.1.0 also prints the terminator of its stored string. Parsers ignore a NUL here.
                out.bytes.push(0);
                out.bytes.extend_from_slice(b"\x1b\\");
            }
            out.map_rest_to_pin(|map| map.last().unwrap_or_else(|| top_left(map)));
        }

        // The screen state comes last because the state above, such as scrolling
        // regions, can move the cursor.
        screen.content = Content::None;
        screen.extra = extra.screen;
        if extra.modes && extra.scrolling_region {
            // In origin mode, which the modes above restore, the cursor position
            // counts from the top-left of the region restored above.
            if t.modes.get(Mode::Origin) {
                screen.cursor_origin = (region.left, region.top);
            }
            // Within the left and right margins, a wrap is pending at the right
            // margin.
            if t.screen().cursor.x <= region.right {
                screen.wrap_column = Some(region.right);
            }
        }
        screen.format(out);
    }

    fn write_palette(&self, out: &mut Vec<u8>) {
        let colors = self.terminal.colors.palette.current.iter().enumerate();
        match self.opts.format() {
            Format::Plain => {}
            Format::Vt => {
                for (i, Rgb { r, g, b }) in colors {
                    emit!(*out, "\x1b]4;{i};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\");
                }
            }
            Format::Html => {
                out.extend_from_slice(b"<style>:root{");
                for (i, Rgb { r, g, b }) in colors {
                    emit!(*out, "--vt-palette-{i}: #{r:02x}{g:02x}{b:02x};");
                }
                out.extend_from_slice(b"}</style>");
            }
        }
    }
}

impl Screen {
    /// Format this screen as a string, replacing any invalid UTF-8. Use
    /// [`ScreenFormatter`] for the exact bytes.
    pub fn format(&self, opts: &Options, extra: &ScreenExtra, content: Content) -> String {
        let mut out = Output::new();
        let mut formatter = ScreenFormatter::new(self, opts);
        formatter.extra = *extra;
        formatter.content = content;
        formatter.format(&mut out);
        out.into_string()
    }
}

impl Terminal {
    /// Format the active screen as a string, replacing any invalid UTF-8. Use
    /// [`TerminalFormatter`] for the exact bytes.
    pub fn format(&self, opts: &Options, extra: &TerminalExtra) -> String {
        self.format_content(opts, extra, Content::All)
    }

    /// Like [`Terminal::format`], for part of the screen.
    pub fn format_content(
        &self,
        opts: &Options,
        extra: &TerminalExtra,
        content: Content,
    ) -> String {
        let mut out = Output::new();
        let mut formatter = TerminalFormatter::new(self, opts);
        formatter.extra = *extra;
        formatter.content = content;
        formatter.format(&mut out);
        out.into_string()
    }
}

#[cfg(test)]
mod pin_map_tests;
#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod tests;
