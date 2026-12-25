//! The state a renderer needs to draw the viewport, updated from a [`Terminal`]. Port of
//! `render.zig` `RenderState`.
//!
//! Keep one [`RenderState`] and call [`RenderState::update`] each frame. Only rows that changed are
//! copied again, and `dirty` on the state and on each row says what changed. The caller clears
//! those flags once it has drawn, with [`RenderState::clean`].
//!
//! # Overscan
//!
//! Set [`RenderState::overscan_request`] to also capture rows above and below the viewport, for
//! example to draw partly visible rows while scrolling smoothly. `row_data` then has room for
//! every requested row, the viewport starts at [`RenderState::viewport_start`], and only the
//! entries in [`RenderState::row_data_range`] hold rows that exist.

mod image;
/// How many cells from the first have the same style ID as it.
fn style_run_len(cells: &[page::Cell]) -> usize {
    const GROUP: usize = 8;
    let first = cells[0];
    // Compare whole groups without a branch for each cell, which the compiler can vectorize.
    let (groups, _) = cells.as_chunks::<GROUP>();
    let same = groups
        .iter()
        .take_while(|group| !group.iter().fold(false, |d, c| d | c.style_differs(first)))
        .count()
        * GROUP;
    same + cells[same..]
        .iter()
        .take_while(|c| !c.style_differs(first))
        .count()
}

#[cfg(test)]
mod tests;

use std::ops::Range;

pub use image::{ImageLayer, ImagePlacement, ImageProtocol, KittyPlacementKind};

use crate::color::{self, Palette, Rgb};
use crate::highlight::Flattened;
use crate::kitty::TerminalGeometry;
use crate::kitty::unicode::PLACEHOLDER;
use crate::modes::Mode;
use crate::page::size::CellCountInt;
use crate::page::style::Style;
use crate::page::{self, ContentTag, Page, Wide};
use crate::pagelist::{Direction, Overflow, PageList, Pin};
use crate::point::{Coordinate, Tag};
use crate::screen::cursor::CursorStyle;
use crate::screen::selection::Selection;
use crate::terminal::{ScreenKey, Terminal};

/// Everything needed to draw the viewport. Port of `render.zig` `RenderState`.
#[derive(Debug, Clone)]
pub struct RenderState {
    /// The viewport size, which is also the size of the active area. Overscan is not included.
    pub rows: CellCountInt,
    pub cols: CellCountInt,
    pub colors: Colors,
    pub cursor: Cursor,
    /// The captured rows from top to bottom. Only the entries in
    /// [`row_data_range`](Self::row_data_range) hold data from the last update.
    pub row_data: Vec<Row>,
    /// What changed since the caller last cleared this.
    pub dirty: Dirty,
    /// The screen this state was built from.
    pub screen: ScreenKey,
    /// The top left of the viewport at the last update. Only compare its value.
    pub viewport_pin: Option<Pin>,
    /// The rows to capture above and below the viewport. Change it only right before an update; the
    /// next update is then a full redraw.
    pub overscan_request: Overscan,
    /// The rows the last update captured above and below the viewport. Less than requested where
    /// the rows don't exist.
    pub overscan: Overscan,
    /// The page list of the last update.
    list_id: Option<u64>,
    /// The `overscan_request` of the last update, which decided the layout of `row_data`.
    captured_request: Overscan,
    selection_cache: Option<SelectionCache>,
    /// Style runs recorded by `begin_update` for `end_update` to write into the cells.
    pending_styles: Vec<PendingRun>,
    images: image::State,
}

/// Used until the embedder or the program sets a color.
const DEFAULT_BACKGROUND: Rgb = Rgb::new(0, 0, 0);
const DEFAULT_FOREGROUND: Rgb = Rgb::new(0xff, 0xff, 0xff);

/// The terminal's colors. Foreground and background are already swapped when the terminal is in
/// reverse color mode. Port of `RenderState.Colors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Option<Rgb>,
    pub palette: Palette,
}

/// The terminal's cursor. Port of `RenderState.Cursor`.
#[derive(Debug, Clone, Copy)]
pub struct Cursor {
    /// The position within the active area.
    pub active: Coordinate,
    /// The position within the viewport, or `None` when the cursor is outside it.
    pub viewport: Option<CursorViewport>,
    /// The cell under the cursor.
    pub cell: page::Cell,
    pub style: Style,
    /// The shape of the cursor, such as a block or a bar.
    pub visual_style: CursorStyle,
    /// The cursor seems to be at a password prompt.
    pub password_input: bool,
    pub visible: bool,
    pub blinking: bool,
}

/// The cursor's position within the viewport. Port of `RenderState.Cursor.Viewport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorViewport {
    pub x: CellCountInt,
    pub y: CellCountInt,
    /// The cursor is on the second half of a wide character.
    pub wide_tail: bool,
}

/// A number of rows above and below the viewport. Port of `RenderState.Overscan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Overscan {
    pub above: CellCountInt,
    pub below: CellCountInt,
}

/// What changed since the last draw. Port of `RenderState.Dirty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dirty {
    /// Nothing changed.
    #[default]
    False,
    /// Some rows changed, and nothing else did.
    Partial,
    /// Colors, dimensions or other global state changed. Draw every row again.
    Full,
}

/// A captured row. Port of `RenderState.Row`.
#[derive(Debug, Clone)]
pub struct Row {
    /// Where the row was in the page list at the last update. Only compare its value.
    pub pin: Pin,
    /// The generation of the page that `pin` points into.
    pub serial: u64,
    pub raw: page::Row,
    /// Set by an update that changed the row, and cleared by the caller.
    pub dirty: bool,
    /// The first and last selected column.
    pub selection: Option<[CellCountInt; 2]>,
    pub highlights: Vec<Highlight>,
    cells: Vec<page::Cell>,
    /// One per cell. Only meaningful where the cell has a style ID.
    styles: Vec<Style>,
    /// The extra codepoints of every multi-codepoint cell, back to back.
    grapheme_data: Vec<u32>,
    /// Where each such cell's codepoints are in `grapheme_data`, ordered by column.
    graphemes: Vec<(CellCountInt, Range<u32>)>,
    /// The runs that `styles` holds, so `end_update` can skip writing the same ones again.
    applied_styles: Vec<StyleRun>,
    /// Whether the row has Kitty placeholder cells.
    has_placeholders: bool,
}

/// Identifies a row of terminal content across updates. Port of `RenderState.Row.Id`.
///
/// A row keeps its ID when it scrolls to another index. If a row has the same ID as in the previous
/// update and is not dirty, its contents are unchanged. IDs are never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowId {
    pub serial: u64,
    pub y: CellCountInt,
}

/// A highlighted part of a row. Port of `RenderState.Highlight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Highlight {
    /// The caller's own tag for the kind of highlight.
    pub tag: u8,
    /// The first and last highlighted column.
    pub range: [CellCountInt; 2],
}

/// A run of cells in one row that share a style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StyleRun {
    start: CellCountInt,
    end: CellCountInt,
    style: Style,
}

/// A style run for the row at index `y` of `row_data`. Port of `RenderState.StyleRun`.
#[derive(Debug, Clone, Copy)]
struct PendingRun {
    y: usize,
    run: StyleRun,
}

/// The ordered bounds of the last selection seen. Port of `RenderState.SelectionCache`.
#[derive(Debug, Clone, Copy)]
struct SelectionCache {
    selection: Selection,
    tl_pin: Pin,
    br_pin: Pin,
}

impl Default for RenderState {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderState {
    /// An empty state. Port of `RenderState.empty`.
    pub fn new() -> Self {
        RenderState {
            rows: 0,
            cols: 0,
            colors: Colors {
                background: DEFAULT_BACKGROUND,
                foreground: DEFAULT_FOREGROUND,
                cursor: None,
                palette: color::DEFAULT,
            },
            cursor: Cursor {
                active: Coordinate::default(),
                viewport: None,
                cell: page::Cell::default(),
                style: Style::default(),
                visual_style: CursorStyle::Block,
                password_input: false,
                visible: true,
                blinking: false,
            },
            row_data: Vec::new(),
            dirty: Dirty::False,
            screen: ScreenKey::Primary,
            viewport_pin: None,
            overscan_request: Overscan::default(),
            overscan: Overscan::default(),
            list_id: None,
            captured_request: Overscan::default(),
            selection_cache: None,
            pending_styles: Vec::new(),
            images: image::State::default(),
        }
    }

    /// Update to the terminal's current state, and clear the terminal's own dirty flags. Port of
    /// `RenderState.update`.
    pub fn update(&mut self, t: &mut Terminal) {
        self.begin_update(t);
        self.end_update();
    }

    /// The part of an update that reads the terminal. Port of `RenderState.beginUpdate`.
    ///
    /// Use this with [`end_update`](Self::end_update) to hold a lock on the terminal for as short
    /// as possible. Between the two calls the cell styles are out of date.
    pub fn begin_update(&mut self, t: &mut Terminal) {
        let key = t.screens.active_key();
        let s = t.screens.active();
        let pages = &s.pages;
        let rows = pages.rows() as usize;
        let viewport_pin = pages.get_top_left(Tag::Viewport);
        let selection = s.selection();

        // The request decides the layout of `row_data`; the counts are limited to rows that exist.
        let above_req = self.overscan_request.above as usize;
        let below_req = self.overscan_request.below as usize;
        let row_data_len = above_req + rows + below_req;

        // SAFETY (this block): the viewport pin is live, and the page list always has `rows` rows
        // from it down.
        let (top_pin, above) = if above_req == 0 {
            (viewport_pin, 0)
        } else {
            match unsafe { viewport_pin.up_overflow(above_req) } {
                Overflow::Offset(p) => (p, above_req),
                Overflow::Overflow { end, remaining } => (end, above_req - remaining),
            }
        };
        let below = if below_req == 0 {
            0
        } else {
            let bottom = unsafe { viewport_pin.down(rows - 1) }.expect("the viewport is full");
            match unsafe { bottom.down_overflow(below_req) } {
                Overflow::Offset(_) => below_req,
                Overflow::Overflow { remaining, .. } => below_req - remaining,
            }
        };
        let overscan = Overscan {
            above: above as CellCountInt,
            below: below as CellCountInt,
        };

        let d = t.flags.dirty;
        let redraw = key != self.screen
            // Another terminal can have its rows at the same addresses.
            || self.list_id != Some(pages.id())
            || d.palette
            || d.reverse_colors
            || d.clear
            || d.preedit
            || d.glyph_glossary
            || s.dirty.selection
            || s.dirty.hyperlink_hover
            || self.rows != pages.rows()
            || self.cols != pages.cols()
            || self.row_data.len() != row_data_len
            // The length is the same if as many rows were added above as removed below.
            || self.captured_request != self.overscan_request
            // Rows may have entered `row_data` that were never built.
            || self.overscan != overscan
            || self.viewport_pin.is_some_and(|old| !old.eql(viewport_pin));

        self.rows = pages.rows();
        self.cols = pages.cols();
        self.list_id = Some(pages.id());
        self.viewport_pin = Some(viewport_pin);
        self.cursor = Cursor {
            active: Coordinate {
                x: s.cursor.x,
                y: u32::from(s.cursor.y),
            },
            // Found again below.
            viewport: None,
            // SAFETY: the screen keeps the cursor's cell pointer valid.
            cell: unsafe { *s.cursor.page_cell },
            style: s.cursor.style,
            visual_style: s.cursor.cursor_style,
            password_input: t.flags.password_input,
            visible: t.modes.get(Mode::CursorVisible),
            blinking: t.modes.get(Mode::CursorBlinking),
        };

        self.colors.cursor = t.colors.cursor.get();
        // Every palette change sets a terminal dirty flag, so skip this large copy otherwise.
        if redraw {
            self.colors.palette = t.colors.palette.current;
        }
        // 1.1.0 only does this while both are set. So a color that a program set and then reset
        // stayed, if the embedder has no defaults.
        let bg = t.colors.background.get().unwrap_or(DEFAULT_BACKGROUND);
        let fg = t.colors.foreground.get().unwrap_or(DEFAULT_FOREGROUND);
        let reverse = t.modes.get(Mode::ReverseColors);
        (self.colors.background, self.colors.foreground) =
            if reverse { (fg, bg) } else { (bg, fg) };

        self.row_data.resize_with(row_data_len, Row::empty);
        // Every row is rebuilt, which replaces any runs left from earlier updates.
        if redraw {
            self.pending_styles.clear();
        }

        let first = above_req - above;
        let end = first + above + rows + below;
        let viewport = above_req..above_req + rows;
        // SAFETY: the cursor's pin is tracked by this page list.
        let cursor_pin = unsafe { *s.cursor.page_pin };
        let mut any_dirty = false;
        let mut runs_changed = false;
        let mut y = first;
        // SAFETY: `top_pin` is live, and nothing changes the page list during the update.
        let mut chunks = unsafe { top_pin.page_iterator(Direction::RightDown, None) };
        while y < end {
            // SAFETY: as above.
            let Some(chunk) = (unsafe { chunks.next() }) else {
                break;
            };
            let (node, start) = (chunk.node, chunk.start as usize);
            let take = (chunk.end as usize - start).min(end - y);

            // The cursor moves without dirtying rows, so look for it in every chunk.
            let cursor_y = cursor_pin.y as usize;
            if node == cursor_pin.node && (start..start + take).contains(&cursor_y) {
                let index = y + (cursor_y - start);
                if viewport.contains(&index) {
                    self.cursor.viewport = Some(CursorViewport {
                        x: s.cursor.x,
                        y: (index - viewport.start) as CellCountInt,
                        // SAFETY: there is a cell to the left when `x > 0`.
                        wide_tail: s.cursor.x > 0
                            && unsafe { (*s.cursor_cell_left(1)).wide() } == Wide::Wide,
                    });
                }
            }

            // SAFETY: the node is live and we have the terminal exclusively. Rows are contiguous,
            // and nothing else refers to them or to the page's dirty flag while this runs.
            let (page, serial, page_dirty, page_rows) = unsafe {
                let page_dirty = std::mem::replace(&mut (*node).data.dirty, false);
                let page: &Page = &(*node).data;
                let page_rows = std::slice::from_raw_parts_mut(page.get_row(start), take);
                (page, (*node).serial, page_dirty, page_rows)
            };
            assert_eq!(page.size.cols, self.cols);

            let out = &mut self.row_data[y..y + take];
            // Pins change even where rows aren't dirty. A chunk's pins are consecutive, so if both
            // ends match then the ones between do too, unless the caller replaced a row. A selection
            // follows the pins, so it doesn't rely on that.
            let pin_at = |i: usize| Pin::with(node, (start + i) as CellCountInt, 0);
            let same = |i: usize| out[i].serial == serial && out[i].pin.eql(pin_at(i));
            if redraw || selection.is_some() || !same(0) || !same(take - 1) {
                for (i, row) in out.iter_mut().enumerate() {
                    row.pin = pin_at(i);
                    row.serial = serial;
                }
            }

            let all = redraw || page_dirty;
            for (i, page_row) in page_rows.iter_mut().enumerate() {
                if !all && !page_row.dirty() {
                    continue;
                }
                any_dirty = true;
                runs_changed |= out[i].has_placeholders;
                // SAFETY: the row belongs to this page.
                unsafe { out[i].rebuild(page, page_row, y + i, &mut self.pending_styles) };
                runs_changed |= out[i].has_placeholders;
                page_row.set_dirty(false);
            }
            y += take;
        }
        assert_eq!(y, end, "the page list has fewer rows than it should");
        self.overscan = overscan;
        self.captured_request = self.overscan_request;

        let geo = TerminalGeometry::new(self.cols, self.rows, t.width_px, t.height_px);
        let captured = &self.row_data[first..end];
        self.images.update(
            s,
            &geo,
            viewport_pin,
            overscan,
            redraw,
            any_dirty,
            runs_changed,
            || captured.iter().any(|row| row.has_placeholders),
        );
        if let Some(sel) = &selection {
            any_dirty |= self.update_selection(&s.pages, sel, redraw, any_dirty);
        }

        if redraw {
            self.screen = key;
            self.dirty = Dirty::Full;
        } else if any_dirty && self.dirty == Dirty::False {
            self.dirty = Dirty::Partial;
        }
        t.flags.dirty = Default::default();
        t.screens.active_mut().dirty = Default::default();
    }

    /// Set each row's selected columns. Returns true if a row lost its selection.
    fn update_selection(
        &mut self,
        pages: &PageList,
        sel: &Selection,
        redraw: bool,
        any_dirty: bool,
    ) -> bool {
        let cached = self
            .selection_cache
            .filter(|c| !redraw && c.selection.eql(sel));
        let cache = match cached {
            Some(_) if !any_dirty => return false,
            Some(c) => c,
            None => {
                let (tl_pin, br_pin) = (sel.top_left(pages), sel.bottom_right(pages));
                *self.selection_cache.insert(SelectionCache {
                    selection: Selection::init(tl_pin, br_pin, sel.rectangle),
                    tl_pin,
                    br_pin,
                })
            }
        };

        // SAFETY (this function): the pins are the selection's own bounds, or equal to them, and
        // the row pins were just captured. All are live.
        let wide = |p: Pin| unsafe { (*p.row_and_cell().1).wide() };
        let coord = |p: Pin| {
            pages
                .point_from_pin(Tag::Screen, p)
                .expect("a live pin is on the screen")
                .coord()
        };
        // A selection that ends on the spacer before a wrapped wide character includes that
        // character. Not cached, since the cell can change.
        let br_pin = if !sel.rectangle && wide(cache.br_pin) == Wide::SpacerHead {
            unsafe { cache.br_pin.right_wrap(1) }.unwrap_or(cache.br_pin)
        } else {
            cache.br_pin
        };
        let (tl, br) = (coord(cache.tl_pin), coord(br_pin));

        let mut lost = false;
        let range = self.row_data_range();
        for row in &mut self.row_data[range] {
            let p = coord(row.pin);
            let Some(row_sel) =
                sel.contained_row_cached(pages, cache.tl_pin, br_pin, row.pin, tl, br, p)
            else {
                if row.selection.take().is_some() {
                    row.dirty = true;
                    lost = true;
                }
                continue;
            };
            let (start, end) = (row_sel.start(), row_sel.end());
            debug_assert!(start.node == end.node && start.y == end.y && start.x <= end.x);
            let on_tail = start.x > 0 && wide(start) == Wide::SpacerTail;
            row.selection = Some([start.x - CellCountInt::from(on_tail), end.x]);
        }
        lost
    }

    /// The part of an update that doesn't need the terminal: fill in the cell styles. Port of
    /// `RenderState.endUpdate`.
    pub fn end_update(&mut self) {
        // One `begin_update` appends all of a row's runs together.
        for segment in self.pending_styles.chunk_by(|a, b| a.y == b.y) {
            let Some(row) = self.row_data.get_mut(segment[0].y) else {
                continue;
            };
            // Usually only the text changed, or a full redraw changed nothing.
            if row.applied_styles.iter().eq(segment.iter().map(|p| &p.run)) {
                continue;
            }
            row.applied_styles.clear();
            // The caller may have replaced the row with a shorter one since.
            let len = row.styles.len();
            for PendingRun { run, .. } in segment {
                let (start, end) = (run.start as usize, run.end as usize);
                row.styles[start.min(len)..end.min(len)].fill(run.style);
                row.applied_styles.push(*run);
            }
        }
        self.pending_styles.clear();
    }

    /// Clear the dirty flags of the state and of every row. Port of `RenderState.clean`.
    pub fn clean(&mut self) {
        self.dirty = Dirty::False;
        for row in &mut self.row_data {
            row.dirty = false;
        }
    }

    /// The index in `row_data` of the viewport's top row. Port of `RenderState.viewportStart`.
    pub fn viewport_start(&self) -> usize {
        self.overscan_request.above as usize
    }

    /// The viewport row of an index in `row_data`: negative above the viewport, and `rows` or more
    /// below it. Port of `RenderState.viewportY`.
    pub fn viewport_y(&self, index: usize) -> isize {
        index as isize - self.viewport_start() as isize
    }

    /// The indices in `row_data` that hold rows from the last update. Port of
    /// `RenderState.rowDataRange`.
    pub fn row_data_range(&self) -> Range<usize> {
        let viewport = self.viewport_start();
        // The request may have changed since the update, so stay within the rows there are.
        let end = viewport + self.rows as usize + self.overscan.below as usize;
        let end = end.min(self.row_data.len());
        viewport
            .saturating_sub(self.overscan.above as usize)
            .min(end)..end
    }

    /// The viewport's rows, without overscan.
    fn viewport_rows(&self) -> &[Row] {
        let start = self.viewport_start();
        self.row_data
            .get(start..start + self.rows as usize)
            .unwrap_or_default()
    }

    /// Add highlights to the rows they cover, with a tag of the caller's choice. Port of
    /// `RenderState.updateHighlightsFlattened`.
    ///
    /// They stay until their row changes. Highlights of pages that no longer exist are ignored.
    pub fn update_highlights_flattened(&mut self, tag: u8, highlights: &[Flattened]) {
        let mut any_dirty = false;
        let last_col = self.cols.saturating_sub(1);
        let range = self.row_data_range();
        for row in &mut self.row_data[range] {
            for hl in highlights {
                for (i, chunk) in hl.chunks.iter().enumerate() {
                    let y = row.pin.y;
                    if chunk.node != row.pin.node
                        || chunk.serial != row.serial
                        || !(chunk.start..chunk.end).contains(&y)
                    {
                        continue;
                    }
                    let is_first = i == 0 && y == chunk.start;
                    let is_last = i == hl.chunks.len() - 1 && y == chunk.end - 1;
                    row.highlights.push(Highlight {
                        tag,
                        range: [
                            if is_first { hl.top_x } else { 0 },
                            if is_last { hl.bot_x } else { last_col },
                        ],
                    });
                    row.dirty = true;
                    any_dirty = true;
                }
            }
        }
        if any_dirty && self.dirty == Dirty::False {
            self.dirty = Dirty::Partial;
        }
    }

    /// Append the viewport's text to `out`, joining wrapped rows. Port of `RenderState.string`.
    ///
    /// Empty cells are written as NUL. `map`, if given, gets the viewport position of every byte.
    pub fn string(&self, out: &mut String, mut map: Option<&mut Vec<Coordinate>>) {
        for (y, row) in (0u32..).zip(self.viewport_rows()) {
            for (x, cell) in (0..).zip(&row.cells) {
                let start = out.len();
                let extra = row.grapheme(x as usize).iter().copied();
                for cp in std::iter::once(cell.codepoint()).chain(extra) {
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                }
                if let Some(map) = &mut map {
                    let len = map.len() + out.len() - start;
                    map.resize(len, Coordinate { x, y });
                }
            }
            if !row.raw.wrap() {
                out.push('\n');
                if let Some(map) = &mut map {
                    let x = row.cells.len() as CellCountInt;
                    map.push(Coordinate { x, y });
                }
            }
        }
    }

    /// The viewport cells that belong to the same OSC 8 hyperlink as the cell at `point`, row by
    /// row. Port of `RenderState.linkCells`.
    ///
    /// `t` must be the terminal of the last update, unchanged since. A row that moved since then
    /// has no links.
    pub fn link_cells(&self, t: &Terminal, point: Coordinate) -> Vec<Coordinate> {
        let rows = self.viewport_rows();
        if point.x >= self.cols || point.y as usize >= rows.len() {
            return Vec::new();
        }

        // Check each stored pin against the live page list, so a stale one is never followed.
        let pages = &t.screen().pages;
        let top = pages.get_top_left(Tag::Viewport);
        let key = |y: usize, x: usize| {
            // SAFETY: the pins come from the live page list, and x is checked against the page.
            unsafe {
                let pin = top.down(y)?;
                let row = &rows[y];
                let page = &(*pin.node).data;
                if (*pin.node).serial != row.serial
                    || pin.node != row.pin.node
                    || pin.y != row.pin.y
                    || x >= page.size.cols as usize
                {
                    return None;
                }
                let (_, cell) = page.get_row_and_cell(x, pin.y as usize);
                if !(*cell).hyperlink() {
                    return None;
                }
                page.hyperlink_key(cell)
            }
        };

        let Some(link) = key(point.y as usize, point.x as usize) else {
            return Vec::new();
        };
        let mut result = Vec::new();
        for (y, row) in rows.iter().enumerate() {
            for (x, cell) in row.cells.iter().enumerate() {
                if cell.hyperlink() && key(y, x).as_ref() == Some(&link) {
                    result.push(Coordinate {
                        x: x as CellCountInt,
                        y: y as u32,
                    });
                }
            }
        }
        result
    }

    /// The image placements found by the last update, including ones that are only partly in the
    /// captured rows. Not in drawing order: sort by layer, then z-index. Port of
    /// `RenderState.imagePlacementIterator`.
    pub fn image_placement_iterator(&self) -> std::slice::Iter<'_, ImagePlacement> {
        self.images.placements.iter()
    }

    /// Changes whenever an update changes the image placements, and also when a row with Kitty
    /// placeholders changes. Only compare it for equality. Port of
    /// `RenderState.imagePlacementsGeneration`.
    pub fn image_placements_generation(&self) -> u64 {
        self.images.generation
    }
}

impl Row {
    fn empty() -> Row {
        Row {
            pin: Pin::default(),
            serial: 0,
            raw: page::Row::default(),
            dirty: true,
            selection: None,
            highlights: Vec::new(),
            cells: Vec::new(),
            styles: Vec::new(),
            grapheme_data: Vec::new(),
            graphemes: Vec::new(),
            applied_styles: Vec::new(),
            has_placeholders: false,
        }
    }

    /// The row's identity across updates. Port of `RenderState.Row.id`.
    pub fn id(&self) -> RowId {
        RowId {
            serial: self.serial,
            y: self.pin.y,
        }
    }

    /// The row's cells, one per column.
    pub fn cells(&self) -> &[page::Cell] {
        &self.cells
    }

    /// The style of the cell at `x`, or the default style if it has none.
    ///
    /// A cell that only has a background color keeps the color in the cell itself, so this returns
    /// the default style for it.
    pub fn style(&self, x: usize) -> Style {
        match self.cells.get(x) {
            Some(cell) if cell.style_id() != 0 => self.styles[x],
            _ => Style::default(),
        }
    }

    /// The codepoints after the first one of the cell at `x`.
    pub fn grapheme(&self, x: usize) -> &[u32] {
        match self
            .graphemes
            .binary_search_by_key(&x, |(cell_x, _)| *cell_x as usize)
        {
            Ok(i) => {
                let range = &self.graphemes[i].1;
                &self.grapheme_data[range.start as usize..range.end as usize]
            }
            Err(_) => &[],
        }
    }

    /// Copy a row from its page, recording its styles in `pending` for `end_update`. Port of
    /// `RowBuilder.row`.
    ///
    /// # Safety
    ///
    /// `page_row` must be a row of `page`.
    unsafe fn rebuild(
        &mut self,
        page: &Page,
        page_row: &page::Row,
        index: usize,
        pending: &mut Vec<PendingRun>,
    ) {
        self.dirty = true;
        self.selection = None;
        self.highlights.clear();
        self.grapheme_data.clear();
        self.graphemes.clear();
        self.raw = *page_row;
        self.raw.set_dirty(false);

        // SAFETY: the row belongs to the page, per the caller.
        let cells: &[page::Cell] = unsafe { &*page.get_cells(page_row) };
        if self.cells.len() != cells.len() {
            self.applied_styles.clear();
            self.styles.clear();
            self.styles.resize(cells.len(), Style::default());
            self.cells.clear();
            self.cells.extend_from_slice(cells);
        } else {
            self.cells.copy_from_slice(cells);
        }

        self.has_placeholders = page_row.kitty_virtual_placeholder()
            && cells.iter().any(|cell| cell.codepoint() == PLACEHOLDER);

        if page_row.styled() {
            let mut x = 0;
            while x < cells.len() {
                let start = x;
                let id = cells[start].style_id();
                x += style_run_len(&cells[start..]);
                if id == 0 {
                    continue;
                }
                pending.push(PendingRun {
                    y: index,
                    run: StyleRun {
                        start: start as CellCountInt,
                        end: x as CellCountInt,
                        // SAFETY: a style ID in a cell is live in the cell's page.
                        style: unsafe { *page.style_by_id(id) },
                    },
                });
            }
        }

        if page_row.grapheme() {
            for (x, cell) in (0..).zip(cells) {
                if cell.content_tag() != ContentTag::CodepointGrapheme {
                    continue;
                }
                let start = self.grapheme_data.len() as u32;
                // SAFETY: the cell is in the page, and its codepoints stay put while we copy.
                if let Some(cps) = unsafe { page.lookup_grapheme(cell) } {
                    self.grapheme_data.extend_from_slice(unsafe { &*cps });
                }
                let end = self.grapheme_data.len() as u32;
                self.graphemes.push((x, start..end));
            }
        }
    }
}
