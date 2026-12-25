//! The viewport/cursor layer over `PageList` (port of `src/terminal/Screen.zig`,
//! commit `2da015cd6`).
//!
//! See `docs/analysis/screen.md` for the maintainer-grade map. In short, this
//! layer owns the cursor (and its style/hyperlink caching against the cursor's
//! page), charset state, the kitty keyboard flag stack, semantic-prompt state,
//! dirty render hints, and the resize entry point; it delegates all memory and
//! layout concerns to `PageList`.
//!
//! Scope of this chunk: cursor management, scrolling, clearing/erase, resize
//! wiring, style/hyperlink caching, dirty plumbing, kitty keyboard, semantic
//! prompt. Selection is SCAFFOLD only; SGR/charset tables and OSC parsing land
//! with sibling chunks (see the `TODO(chunk:*)` markers).

pub mod cursor;
pub mod hyperlink;
pub mod kitty_key;
pub mod selection;
pub mod selection_gesture;
pub mod semantic;

use crate::page::ref_set::AddError;
use crate::page::size::CellCountInt;
use crate::page::style::{self, Style};
use crate::page::{
    Cell, HyperlinkInsertId, InsertHyperlinkError, Page, SemanticContent,
    SemanticPrompt as RowSemanticPrompt,
};
use crate::pagelist::{
    BlankExtent, Direction, IncreaseCapacity, PageList, Pin, Resize as PageResize, ResizeBlank,
    ResizeCursor, Scroll as PageScroll,
};
use crate::point::{Point, Tag};

use crate::charsets::CharsetState;
use cursor::{Cursor, CursorCopy, SavedCursor};
use hyperlink::{Hyperlink, HyperlinkId};
use kitty_key::FlagStack;
use selection::{Order, Selection, TrackedSelection};
use semantic::{PromptKind, Redraw, SemanticPrompt};

/// The character protection mode. Port of `ansi.ProtectedMode`. Owned as
/// Terminal-adjacent state but stored on `Screen` because erase paths read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtectedMode {
    #[default]
    Off,
    Iso,
    Dec,
}

/// Renderer-facing dirty flags. Port of `Screen.Dirty`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dirty {
    /// Set when the selection is set or unset (regardless of change).
    pub selection: bool,
    /// Set when a hovered OSC8 hyperlink dirties the full screen.
    pub hyperlink_hover: bool,
}

/// Options for constructing a [`Screen`]. Port of `Screen.Options`.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
    /// How many bytes of scrollback to keep. `None` is unlimited, and zero
    /// disables scrollback.
    pub max_scrollback_bytes: Option<usize>,
    /// How many rows of scrollback to keep, not counting the active area. `None`
    /// is unlimited. Only whole pages are dropped, so a bit more is kept, and at
    /// least one page.
    pub max_scrollback_lines: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            cols: 80,
            rows: 24,
            max_scrollback_bytes: Some(0),
            max_scrollback_lines: None,
        }
    }
}

/// Scroll behaviors. Port of `Screen.Scroll` (mirrors `PageList.Scroll`).
#[derive(Debug, Clone, Copy)]
pub enum Scroll {
    Active,
    Top,
    Pin(Pin),
    Row(usize),
    DeltaRow(isize),
    DeltaPrompt(isize),
}

/// Resize options. Port of `Screen.Resize`.
#[derive(Debug, Clone, Copy)]
pub struct Resize {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
    pub reflow: bool,
    pub prompt_redraw: Redraw,
    /// Whether the resize may pull rows out of scrollback back into the active
    /// area.
    pub pull_scrollback: bool,
}

/// The viewport/cursor layer. Port of `Screen`.
pub struct Screen {
    /// The paged scrollback list.
    pub(crate) pages: PageList,

    /// Special case: no scrollback whatsoever (PageList rounds max_size 0 up).
    pub no_scrollback: bool,

    /// The current cursor.
    pub(crate) cursor: Cursor,

    /// The saved cursor (DECSC).
    pub saved_cursor: Option<SavedCursor>,

    /// The selection for this screen (if any). This MUST be a tracked selection,
    /// otherwise it will become invalid. Prefer [`Screen::select`] /
    /// [`Screen::clear_selection`] over mutating this directly. Port of
    /// `Screen.selection`.
    pub(crate) selection: Option<TrackedSelection>,

    /// The charset state. See [`crate::charsets::CharsetState`].
    pub charset: CharsetState,

    /// The most-recently-seen protected-mode kind. Port of
    /// `Screen.protected_mode`. Turning protection off does
    /// not clear it, because `eraseChars` and friends depend on knowing the
    /// most recent mode. Only a reset does.
    pub protected_mode: ProtectedMode,

    /// The kitty keyboard settings.
    pub kitty_keyboard: FlagStack,

    /// Semantic prompt (OSC 133) state.
    pub semantic_prompt: SemanticPrompt,

    /// Dirty flags for the renderer.
    pub dirty: Dirty,

    /// Kitty graphics image storage for this screen. Port of
    /// `Screen.kitty_images` (`ImageStorage`, one per screen). The exec layer
    /// (`kitty::exec`) mutates this in response to APC graphics commands.
    pub kitty_images: crate::kitty::ImageStorage,

    /// In-progress chunked kitty graphics transfer, if any. Port of
    /// `ImageStorage.loading` (which in Zig lives on the storage but which the
    /// Rust `ImageStorage` model deliberately leaves to the exec layer, see
    /// `docs/analysis/kitty-graphics.md`). `None` when no `m=1` chunked
    /// transmission is mid-flight.
    pub kitty_loading: Option<crate::kitty::LoadingImage>,
}

impl Screen {
    /// Initialize a new screen. Port of `init`.
    pub fn init(opts: Options) -> Screen {
        let mut pages = PageList::init(opts.cols, opts.rows, opts.max_scrollback_bytes);
        pages.set_max_lines(opts.max_scrollback_lines);

        // Track a pin for the cursor at the first page's top-left.
        let page_pin = pages.track_pin(Pin::at(pages.head_node()));
        // SAFETY: the pin was just tracked and is valid.
        let (page_row, page_cell) = unsafe { (*page_pin).row_and_cell() };

        Screen {
            pages,
            no_scrollback: opts.max_scrollback_bytes == Some(0),
            cursor: Cursor::new(page_pin, page_row, page_cell),
            saved_cursor: None,
            selection: None,
            charset: CharsetState::default(),
            protected_mode: ProtectedMode::default(),
            kitty_keyboard: FlagStack::default(),
            semantic_prompt: SemanticPrompt::default(),
            dirty: Dirty::default(),
            kitty_images: crate::kitty::ImageStorage::new(),
            kitty_loading: None,
        }
    }

    /// The rows of the screen and its scrollback.
    pub fn pages(&self) -> &PageList {
        &self.pages
    }

    /// Follow `pin` as the contents move, or `None` if it is not on this screen.
    pub fn track(&mut self, pin: Pin) -> Option<crate::pagelist::TrackedPin> {
        self.pages.track(pin)
    }

    /// Follow a highlight as the contents move, or `None` if it is not on this screen.
    pub fn track_highlight(
        &mut self,
        highlight: crate::highlight::Untracked,
    ) -> Option<crate::highlight::Tracked> {
        highlight.track(&mut self.pages)
    }

    /// Search the screen and its scrollback for `needle`, from the end. Pass
    /// [`Screen::pages`] to [`PageListSearch::feed`](crate::search::PageListSearch::feed).
    pub fn search_from_end(&mut self, needle: &[u8]) -> crate::search::PageListSearch {
        crate::search::PageListSearch::from_end(needle, &mut self.pages)
    }

    /// The size and position of a scrollbar for the view.
    pub fn scrollbar(&mut self) -> crate::pagelist::Scrollbar {
        self.pages.scrollbar()
    }

    /// Make the next render draw every row again.
    pub fn mark_all_dirty(&mut self) {
        self.pages.mark_all_dirty();
    }

    /// Store a Kitty image, and discard old ones if there is no room.
    pub fn add_image(
        &mut self,
        image: crate::kitty::Image,
    ) -> Result<(), crate::kitty::storage::AddImageError> {
        self.kitty_images.add_image(&mut self.pages, image)
    }

    /// Delete Kitty images or their placements, as the Kitty delete command does.
    pub fn delete_images(
        &mut self,
        geometry: &crate::kitty::TerminalGeometry,
        delete: crate::kitty::command::Delete,
    ) {
        let cursor = (self.cursor.x, self.cursor.y);
        self.kitty_images
            .delete(&mut self.pages, geometry, cursor, delete);
    }

    /// The cursor: its position, and the style that new text gets.
    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    /// Assert screen-local consistency (cursor pin vs. cached x/y). Port of
    /// `assertIntegrity`. Opt-in via the `slow_runtime_safety` feature,
    /// matching upstream's build option of the same name.
    #[inline]
    pub fn assert_integrity(&self) {
        #[cfg(feature = "slow_runtime_safety")]
        {
            assert!(self.cursor.x < self.pages.cols());
            assert!(self.cursor.y < self.pages.rows());

            // SAFETY: cursor pin is a live tracked pin.
            let pin = unsafe { *self.cursor.page_pin };
            let pt = self
                .pages
                .point_from_pin(Tag::Active, pin)
                .expect("cursor pin outside active area");
            assert_eq!(self.cursor.x, pt.coord.x);
            assert_eq!(self.cursor.y as u32, pt.coord.y);
        }
    }

    /// Empty image storage with the limits and decoder of `from`, for a screen
    /// that replaces or joins it.
    pub(crate) fn inherit_image_settings(
        from: &crate::kitty::ImageStorage,
    ) -> crate::kitty::ImageStorage {
        let mut images = crate::kitty::ImageStorage::new();
        images.image_limits = from.image_limits.clone();
        images.total_limit = from.total_limit;
        images.png_decoder = from.png_decoder;
        images.log = from.log.clone();
        images
    }

    /// Reset per DEC RIS. Port of `reset`.
    pub fn reset(&mut self) {
        self.pages.reset();

        // The reset preserves tracked pins, so the cursor pin is still valid and
        // should be at top-left.
        let cursor_pin = self.cursor.page_pin;
        // SAFETY: cursor pin is live and, post-reset, at the first page.
        unsafe {
            debug_assert_eq!((*cursor_pin).node, self.pages.head_node());
            debug_assert_eq!((*cursor_pin).x(), 0);
            debug_assert_eq!((*cursor_pin).y(), 0);
            // The page list marks every pin it moved as garbage, but this one
            // is where the cursor belongs, and image placements copy it.
            (*cursor_pin).garbage = false;
            let (row, cell) = (*cursor_pin).row_and_cell();
            self.cursor = Cursor::new(cursor_pin, row, cell);
        }

        self.saved_cursor = None;
        self.charset = CharsetState::default();
        self.kitty_keyboard = FlagStack::default();
        self.protected_mode = ProtectedMode::Off;
        self.semantic_prompt = SemanticPrompt::default();
        // Tear down any kitty graphics state (untracking placement pins).
        // The settings belong to the embedder, and the dirty counter has to move
        // on from the value that a consumer last saw.
        self.kitty_images.deinit(&mut self.pages);
        let dirty = self.kitty_images.dirty;
        self.kitty_images = Self::inherit_image_settings(&self.kitty_images);
        self.kitty_images.dirty = dirty;
        self.kitty_images.mark_dirty();
        self.kitty_loading = None;
        self.clear_selection();
    }

    /// Clone the screen for the region `[top, bot]`. Copies dimensions and cell
    /// data; does NOT copy kitty images or live hyperlink cursor state (matching
    /// Zig — clone is for read-only ops). The selection is preserved (and clipped
    /// to the cloned area) via the tracked-pin remap. Port of `clone`.
    pub fn clone(&self, top: Point, bot: Option<Point>) -> Screen {
        let mut remap: Vec<(*mut Pin, *mut Pin)> = Vec::new();
        let mut pages = self.pages.clone(top, bot, Some(&mut remap));

        // Find the cursor in the clone. If it isn't in the clone's active area,
        // move it to the top-left of that area (a screen must have SOME cursor).
        let cursor = {
            let remapped = remap
                .iter()
                .find(|(old, _)| *old == self.cursor.page_pin)
                .map(|(_, new)| *new);
            let mut chosen: Option<Cursor> = None;
            if let Some(p) = remapped {
                // SAFETY: p is a live tracked pin in `pages`.
                let pin = unsafe { *p };
                if let Some(pt) = pages.point_from_pin(Tag::Active, pin) {
                    // SAFETY: p live.
                    let (row, cell) = unsafe { (*p).row_and_cell() };
                    let mut c = Cursor::new(p, row, cell);
                    c.x = pt.coord.x;
                    c.y = pt.coord.y as CellCountInt;
                    chosen = Some(c);
                }
            }
            chosen.unwrap_or_else(|| {
                // 1.1.0 uses the first row, which is history when the clone
                // has more rows than the screen, so its pin and position differ.
                let page_pin = pages.track_pin(pages.get_top_left(Tag::Active));
                // SAFETY: just tracked.
                let (row, cell) = unsafe { (*page_pin).row_and_cell() };
                Cursor::new(page_pin, row, cell)
            })
        };

        // Preserve the selection if we have one, clipping to the cloned area.
        let remap_get = |old: *mut Pin| -> Option<*mut Pin> {
            remap.iter().find(|(o, _)| *o == old).map(|(_, n)| *n)
        };
        let selection = self.selection.and_then(|sel| {
            // Order the (tracked) endpoints tl/br by pin pointer.
            let (tl, br) = match sel.get(&self.pages)?.order(&self.pages) {
                Order::Forward | Order::MirroredForward => (sel.start, sel.end),
                Order::Reverse | Order::MirroredReverse => (sel.end, sel.start),
            };

            let start_pin: *mut Pin = match remap_get(tl) {
                Some(p) => p,
                None => {
                    // tl fell outside the clone.
                    if remap_get(br).is_none() {
                        // Either the whole selection is out of bounds or the
                        // clone is within the selection. Decide via the clone
                        // top's screen y.
                        let clone_top = self.pages.pin(top)?;
                        let clone_top_y = self
                            .pages
                            .point_from_pin(Tag::Screen, clone_top)
                            .unwrap()
                            .coord
                            .y;
                        // SAFETY: tracked pin pointers live.
                        let br_y = self
                            .pages
                            .point_from_pin(Tag::Screen, unsafe { *br })
                            .unwrap()
                            .coord
                            .y;
                        let tl_y = self
                            .pages
                            .point_from_pin(Tag::Screen, unsafe { *tl })
                            .unwrap()
                            .coord
                            .y;
                        if br_y < clone_top_y {
                            return None;
                        }
                        if tl_y > clone_top_y {
                            return None;
                        }
                    }
                    // Move the top pin back in bounds to the top row. During
                    // incomplete reflow the destination page may be narrower, so
                    // clamp the retained rectangle column to it. Port of
                    // upstream 607160657.
                    // SAFETY: tl pin pointer live; head node live.
                    let tl_x = unsafe { (*tl).x };
                    let head = pages.head_node();
                    let mut p = Pin::at(head);
                    if sel.rectangle {
                        let head_cols = unsafe { pages.node_data(head).size.cols };
                        p.x = tl_x.min(head_cols - 1);
                    }
                    pages.track_pin(p)
                }
            };

            // Move the bottom-right pin back in bounds if it isn't already.
            let end_pin: *mut Pin = match remap_get(br) {
                Some(p) => p,
                None => {
                    // SAFETY: br pin pointer live; last node live.
                    let br_x = unsafe { (*br).x };
                    let last = pages.last_node();
                    // Use the LAST NODE's width, not the pagelist's: mid-reflow
                    // the owning page may be narrower, and a retained br.x could
                    // fall outside it. Port of upstream 607160657.
                    let last_size = unsafe { pages.node_data(last).size };
                    let last_cols = last_size.cols;
                    let x = if sel.rectangle {
                        br_x.min(last_cols - 1)
                    } else {
                        last_cols - 1
                    };
                    let p = Pin::with(last, last_size.rows - 1, x);
                    pages.track_pin(p)
                }
            };

            Some(TrackedSelection {
                start: start_pin,
                end: end_pin,
                rectangle: sel.rectangle,
            })
        });

        let result = Screen {
            pages,
            no_scrollback: self.no_scrollback,
            cursor,
            saved_cursor: None,
            selection,
            charset: CharsetState::default(),
            protected_mode: ProtectedMode::default(),
            kitty_keyboard: FlagStack::default(),
            semantic_prompt: self.semantic_prompt,
            dirty: self.dirty,
            // Clone does not copy kitty images (matches Zig `Screen.clone`,
            // which is for read-only ops and omits image storage).
            kitty_images: crate::kitty::ImageStorage::new(),
            kitty_loading: None,
        };
        result.assert_integrity();
        result
    }

    // ---- small helpers -------------------------------------------------

    /// The cursor's current page (mutable).
    ///
    /// # Safety
    /// The cursor pin must be live (always true for a tracked cursor pin).
    pub(crate) unsafe fn cursor_page(&self) -> *mut Page {
        unsafe {
            let node = (*self.cursor.page_pin).node;
            self.pages.node_page_ptr(node)
        }
    }

    /// Refresh the cached `page_row`/`page_cell` from the cursor pin.
    ///
    /// # Safety
    /// The cursor pin must be valid.
    unsafe fn refresh_cursor_pointers(&mut self) {
        unsafe {
            let (row, cell) = (*self.cursor.page_pin).row_and_cell();
            self.cursor.page_row = row;
            self.cursor.page_cell = cell;
        }
    }

    /// The blank cell to use when preserving the cursor bg. Port of `blankCell`.
    ///
    /// If the cursor's style has an explicit background color, blanked cells
    /// carry that background (a `BgColor*` cell); otherwise the plain default
    /// cell.
    pub(crate) fn blank_cell(&self) -> Cell {
        if self.cursor.style_id == style::DEFAULT_ID {
            return Cell::default();
        }
        self.cursor.style.bg_cell().unwrap_or_default()
    }

    /// The active dimensions.
    pub fn cols(&self) -> CellCountInt {
        self.pages.cols()
    }
    pub fn rows(&self) -> CellCountInt {
        self.pages.rows()
    }

    // ---- cursor motion (fast paths) ------------------------------------

    /// Move the cursor right by `n` (no wrapping). Port of `cursorRight`.
    pub fn cursor_right(&mut self, n: CellCountInt) {
        debug_assert!(self.cursor.x + n < self.pages.cols());
        // SAFETY: bounds asserted; the cell pointer stays within the row.
        unsafe {
            self.cursor.page_cell = self.cursor.page_cell.add(n as usize);
            (*self.cursor.page_pin).x += n;
        }
        self.cursor.x += n;
        self.assert_integrity();
    }

    /// Move the cursor left by `n`. Port of `cursorLeft`.
    pub fn cursor_left(&mut self, n: CellCountInt) {
        debug_assert!(self.cursor.x >= n);
        // SAFETY: bounds asserted.
        unsafe {
            self.cursor.page_cell = self.cursor.page_cell.sub(n as usize);
            (*self.cursor.page_pin).x -= n;
        }
        self.cursor.x -= n;
        self.assert_integrity();
    }

    /// The cell `n` to the right of the cursor. Port of `cursorCellRight`.
    /// Retained as a faithful port of the Screen API; consumed once the print
    /// pipeline (Terminal chunk) lands.
    ///
    /// # Safety
    /// `cursor.x + n < cols`.
    #[allow(dead_code)]
    pub(crate) unsafe fn cursor_cell_right(&self, n: CellCountInt) -> *mut Cell {
        debug_assert!(self.cursor.x + n < self.pages.cols());
        unsafe { self.cursor.page_cell.add(n as usize) }
    }

    /// The cell `n` to the left of the cursor. Port of `cursorCellLeft`.
    ///
    /// # Safety
    /// `cursor.x >= n`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) unsafe fn cursor_cell_left(&self, n: CellCountInt) -> *mut Cell {
        debug_assert!(self.cursor.x >= n);
        unsafe { self.cursor.page_cell.sub(n as usize) }
    }

    /// Move the cursor up by `n`. Port of `cursorUp`.
    pub fn cursor_up(&mut self, n: CellCountInt) {
        debug_assert!(self.cursor.y >= n);
        self.cursor.y -= n; // must precede cursor_change_pin
        // SAFETY: cursor pin valid; up(n) succeeds because y >= n.
        let new = unsafe { (*self.cursor.page_pin).up(n as usize).unwrap() };
        self.cursor_change_pin(new);
        // SAFETY: cursor pin valid after change.
        unsafe { self.refresh_cursor_pointers() };
        self.assert_integrity();
    }

    /// The row `n` rows above the cursor, without moving the cursor. Port of
    /// `cursorRowUp` — used by `Terminal::cursor_left`'s reverse-wrap logic to
    /// inspect the previous row's `wrap` flag.
    ///
    /// # Safety
    /// The caller must guarantee `cursor.y >= n` (a row exists `n` above).
    pub(crate) unsafe fn cursor_row_up(&self, n: CellCountInt) -> *mut crate::page::Row {
        debug_assert!(self.cursor.y >= n);
        // SAFETY: cursor pin valid; up(n) succeeds because y >= n (caller-asserted).
        unsafe {
            let pin = (*self.cursor.page_pin).up(n as usize).unwrap();
            let (row, _) = pin.row_and_cell();
            row
        }
    }

    /// Move the cursor down by `n`. Port of `cursorDown`.
    pub fn cursor_down(&mut self, n: CellCountInt) {
        debug_assert!(self.cursor.y + n < self.pages.rows());
        self.cursor.y += n; // must precede cursor_change_pin
        // SAFETY: cursor pin valid; down(n) succeeds because y+n < rows.
        let new = unsafe { (*self.cursor.page_pin).down(n as usize).unwrap() };
        self.cursor_change_pin(new);
        // SAFETY: cursor pin valid after change.
        unsafe { self.refresh_cursor_pointers() };
        self.assert_integrity();
    }

    /// Move the cursor to an absolute column. Port of `cursorHorizontalAbsolute`.
    pub fn cursor_horizontal_absolute(&mut self, x: CellCountInt) {
        debug_assert!(x < self.pages.cols());
        // SAFETY: cursor pin valid; the cell pointer stays within the row.
        unsafe {
            let pin = self.cursor.page_pin;
            let old = (*pin).x;
            self.cursor.page_cell = self.cursor.page_cell.sub(old.into()).add(x.into());
            (*pin).x = x;
        }
        self.cursor.x = x;
        self.assert_integrity();
    }

    /// Move the cursor to an absolute position. Port of `cursorAbsolute`.
    pub fn cursor_absolute(&mut self, x: CellCountInt, y: CellCountInt) {
        debug_assert!(x < self.pages.cols());
        debug_assert!(y < self.pages.rows());

        // SAFETY: cursor pin valid; up/down within bounds by the y comparison.
        let mut page_pin = unsafe {
            use std::cmp::Ordering;
            match y.cmp(&self.cursor.y) {
                Ordering::Less => (*self.cursor.page_pin)
                    .up((self.cursor.y - y) as usize)
                    .unwrap(),
                Ordering::Greater => (*self.cursor.page_pin)
                    .down((y - self.cursor.y) as usize)
                    .unwrap(),
                Ordering::Equal => *self.cursor.page_pin,
            }
        };
        page_pin.x = x;
        self.cursor.x = x; // must precede cursor_change_pin
        self.cursor.y = y;
        self.cursor_change_pin(page_pin);
        // SAFETY: cursor pin valid after change.
        unsafe { self.refresh_cursor_pointers() };
        self.assert_integrity();
    }

    /// Expensive recovery: rebuild all cached cursor state from the pin. Port of
    /// `cursorReload`.
    pub fn cursor_reload(&mut self) {
        // The tracked pin is always accurate. Derive the active point; if the
        // pin points outside the active area, repoint it to the active top-left.
        // SAFETY: cursor pin is live.
        let pt = unsafe {
            match self
                .pages
                .point_from_pin(Tag::Active, *self.cursor.page_pin)
            {
                Some(pt) => pt,
                None => {
                    // The cached pointers may be stale, and cursor_change_pin
                    // marks the old cursor row dirty through them.
                    self.refresh_cursor_pointers();

                    // The style and hyperlink ids only mean something on the
                    // page the pin points at, so the move has to go through
                    // cursor_change_pin, which migrates them.
                    let pin = self.pages.pin(Point::active(0, 0)).unwrap();
                    self.cursor.x = 0;
                    self.cursor.y = 0;
                    self.cursor_change_pin(pin);

                    // Growing the new page can move the pin again.
                    self.pages
                        .point_from_pin(Tag::Active, *self.cursor.page_pin)
                        .unwrap()
                }
            }
        };

        self.cursor.x = pt.coord.x;
        self.cursor.y = pt.coord.y as CellCountInt;
        // SAFETY: cursor pin valid.
        unsafe { self.refresh_cursor_pointers() };
        self.assert_integrity();
    }

    /// Mark the cursor row dirty. Port of `cursorMarkDirty`.
    #[inline]
    pub fn cursor_mark_dirty(&mut self) {
        // SAFETY: cursor page_row is a cached live pointer.
        unsafe {
            (*self.cursor.page_row).set_dirty(true);
        }
    }

    /// The ONLY sanctioned writer of `cursor.page_pin`. Migrates style/hyperlink
    /// across pages and marks dirty. Port of `cursorChangePin`.
    fn cursor_change_pin(&mut self, new: Pin) {
        // Moving the cursor affects run-splitting (ligatures): dirty both rows.
        // SAFETY: both pins are valid.
        unsafe {
            if !(*self.cursor.page_pin).eql(new) {
                self.cursor_mark_dirty();
                new.mark_dirty();
            }
        }

        // Same page: just update the pin, no state migration.
        if unsafe { (*self.cursor.page_pin).node } == new.node {
            unsafe {
                *self.cursor.page_pin = new;
            }
            return;
        }

        // Release the old style from the old page (directly, because the cursor
        // position may already have moved but the pin hasn't).
        let old_style = if self.cursor.style_id == style::DEFAULT_ID {
            None
        } else {
            Some(self.cursor.style)
        };
        if old_style.is_some() {
            // SAFETY: cursor page live; style_id valid in it.
            unsafe {
                let page = self.cursor_page();
                let mem = (*page).memory_mut();
                (*page).styles().release(mem, self.cursor.style_id);
            }
            self.cursor.style = Style::default();
            self.cursor.style_id = style::DEFAULT_ID;
        }

        // Release the old hyperlink from the old page. Adding the style below can
        // grow the new page, which adds the cursor's hyperlink to the grown page,
        // so the cursor must not have one until then.
        let old_hyperlink = self.cursor.hyperlink.take();
        if old_hyperlink.is_some() {
            // SAFETY: cursor page live; hyperlink_id valid in it.
            unsafe {
                let page = self.cursor_page();
                let mem = (*page).memory_mut();
                (*page)
                    .hyperlink_set_mut()
                    .release(mem, self.cursor.hyperlink_id);
            }
            self.cursor.hyperlink_id = 0;
        }

        // Move to the new page.
        // SAFETY: cursor pin live.
        unsafe {
            *self.cursor.page_pin = new;
        }

        // Migrate the style onto the new page.
        if let Some(s) = old_style {
            self.cursor.style = s;
            if self.manual_style_update().is_err() {
                self.cursor.style = Style::default();
                self.cursor.style_id = 0;
            }
        }

        // Migrate the hyperlink onto the new page.
        if let Some(link) = old_hyperlink {
            let id = link.explicit_id().map(|s| s.to_vec());
            let _ = self.start_hyperlink(&link.uri, id.as_deref());
        }
    }

    // ---- style caching -------------------------------------------------

    /// Re-intern `cursor.style` on the cursor's current page, releasing the old
    /// id. Port of `manualStyleUpdate`. Returns `Err` only on unrecoverable OOM.
    #[allow(clippy::result_unit_err)]
    pub fn manual_style_update(&mut self) -> Result<(), ()> {
        // SAFETY: cursor page live throughout.
        unsafe {
            let page = self.cursor_page();
            let mem = (*page).memory_mut();

            // Release the previous non-default style.
            if self.cursor.style_id != style::DEFAULT_ID {
                (*page).styles().release(mem, self.cursor.style_id);
            }

            // Default style: reset to id 0.
            if self.cursor.style.is_default() {
                self.cursor.style_id = style::DEFAULT_ID;
                self.assert_integrity();
                return Ok(());
            }

            // Clear id first so a capacity adjustment (which re-enters here)
            // falls back to the default cleanly.
            self.cursor.style_id = style::DEFAULT_ID;

            let value = self.cursor.style;
            match (*page).styles().add(mem, value) {
                Ok(id) => {
                    self.cursor.style_id = id;
                    self.assert_integrity();
                    Ok(())
                }
                Err(err) => {
                    // Style map full: grow style capacity. Needs rehash: clone
                    // at the same capacity (compacts dead IDs). Either can hit
                    // OutOfSpace, in which case split the page. Then retry.
                    let adjustment = match err {
                        AddError::OutOfMemory => Some(IncreaseCapacity::Styles),
                        AddError::NeedsRehash => None,
                    };
                    let node = (*self.cursor.page_pin).node;
                    match self.increase_capacity(node, adjustment) {
                        Ok(_) => {}
                        Err(()) => {
                            // OutOfSpace: split the page and retry on the (new)
                            // cursor page.
                            let pin = *self.cursor.page_pin;
                            if self.split_for_capacity(pin).is_err() {
                                return Err(());
                            }
                        }
                    }

                    let page = self.cursor_page();
                    let mem = (*page).memory_mut();
                    match (*page).styles().add(mem, value) {
                        Ok(id) => {
                            self.cursor.style_id = id;
                            self.assert_integrity();
                            Ok(())
                        }
                        Err(_) => Err(()),
                    }
                }
            }
        }
    }

    /// Raw wrapper over `PageList::increase_capacity`.
    ///
    /// # Safety-adjacent
    /// `node` must be live. Returns `Err(())` on OutOfSpace.
    fn increase_capacity_raw(
        &mut self,
        node: *mut crate::pagelist::Node,
        adjustment: Option<IncreaseCapacity>,
    ) -> Result<*mut crate::pagelist::Node, ()> {
        // SAFETY: node is live (a cursor/tracked-pin node).
        unsafe { self.pages.increase_capacity(node, adjustment) }
    }

    /// Screen's wrapper over `PageList::increase_capacity` that re-adds the
    /// cursor style/hyperlink when the cursor's own page is reallocated. Port of
    /// `increaseCapacity`. Returns `Err(())` on OutOfSpace.
    fn increase_capacity(
        &mut self,
        node: *mut crate::pagelist::Node,
        adjustment: Option<IncreaseCapacity>,
    ) -> Result<*mut crate::pagelist::Node, ()> {
        // If not the cursor page, it's a plain operation (increase_capacity
        // updates all tracked pins, including the cursor, already).
        // SAFETY: cursor pin live.
        if node != unsafe { (*self.cursor.page_pin).node } {
            return self.increase_capacity_raw(node, adjustment);
        }

        // Cursor page: after realloc, re-add the cursor style and hyperlink.
        let new_node = self.increase_capacity_raw(node, adjustment)?;

        self.cursor_page_replaced();
        Ok(new_node)
    }

    /// The page under the cursor was replaced by one that does not hold the
    /// cursor's style and hyperlink references. Add them, and reload the cached
    /// cursor state. Port of `cursorPageReplaced`.
    fn cursor_page_replaced(&mut self) {
        // Re-add the style. If the page has no room, degrade to the default.
        if self.cursor.style_id != style::DEFAULT_ID {
            // SAFETY: the cursor pin is live and points at the new page.
            let added = unsafe {
                let page = self.cursor_page();
                let mem = (*page).memory_mut();
                (*page).styles().add(mem, self.cursor.style)
            };
            match added {
                Ok(id) => self.cursor.style_id = id,
                Err(_) => {
                    self.cursor.style = Style::default();
                    self.cursor.style_id = style::DEFAULT_ID;
                }
            }
        }

        // Re-add the hyperlink. The old reference went with the old page.
        if let Some(link) = self.cursor.hyperlink.take() {
            self.cursor.hyperlink_id = 0;
            let _ = self.start_hyperlink_once(&link);
        }

        // Reload the cursor since the pin changed.
        self.cursor_reload();
    }

    /// Copy the cells `[x_start, x_end)` of a row on another page into row
    /// `dst_y` of `node`, growing or splitting `node` to make room for what the
    /// row refers to. Returns the node that holds the row afterwards. Port of
    /// `clonePartialRowGrowCapacity`.
    ///
    /// # Safety
    /// `node` must be a live node of this screen with more than `dst_y` rows.
    /// `src_page` and `src_row` must be live and on a different page.
    pub(crate) unsafe fn clone_partial_row_grow_capacity(
        &mut self,
        node: *mut crate::pagelist::Node,
        dst_y: usize,
        src_page: *const Page,
        src_row: *const crate::page::Row,
        x_start: usize,
        x_end: usize,
    ) -> *mut crate::pagelist::Node {
        let mut current = node;
        let mut y = dst_y;
        loop {
            // SAFETY: `current` is live: it is the caller's node, the node that
            // replaced it, or the node of a tracked pin. The source page is a
            // different one, and is never grown or split here.
            let result = unsafe {
                let page: *mut Page = self.pages.node_page_ptr(current);
                debug_assert!(!std::ptr::eq(page as *const Page, src_page));
                let row = (*page).get_row(y);
                (*page).clone_partial_row_from(src_page, row, src_row, x_start, x_end)
            };
            let Err(err) = result else {
                return current;
            };

            // Make room for what didn't fit and retry the copy.
            let adjustment = IncreaseCapacity::for_clone_error(err);
            if let Ok(grown) = self.increase_capacity(current, adjustment) {
                current = grown;
                continue;
            }

            // The page is at its maximum size, so split it. That can move the
            // cursor's row, and adding its style to the new page can replace a
            // page again. A tracked pin on our row follows all of that.
            // SAFETY: `current` is live and has row `y`.
            let rows = unsafe { (*self.pages.node_page_ptr(current)).size.rows };
            let pin = self
                .pages
                .track_pin(Pin::with(current, y as CellCountInt, 0));
            let split = self.split(Pin::with(current, rows / 2, 0));
            // SAFETY: the pin is tracked until it is released here.
            unsafe {
                current = (*pin).node;
                y = (*pin).y as usize;
            }
            self.pages.untrack_pin(pin);
            if split.is_err() {
                // Last resort: keep the row's text and whatever else fits.
                // SAFETY: as for the copy above.
                unsafe {
                    let page: *mut Page = self.pages.node_page_ptr(current);
                    let row = (*page).get_row(y);
                    (*page).clone_partial_row_from_lossy(src_page, row, src_row, x_start, x_end);
                }
                return current;
            }
        }
    }

    /// Split the cursor page at `pin` so the pinned row lands on the page with
    /// less used capacity. Port of `splitForCapacity`.
    fn split_for_capacity(&mut self, pin: Pin) -> Result<(), ()> {
        // SAFETY: pin is the cursor pin (live).
        let (bytes_above, bytes_below) = unsafe {
            let page = pin.page();
            let cap_above = (*page).exact_row_capacity(0, pin.y() as usize + 1);
            let cap_below =
                (*page).exact_row_capacity(pin.y() as usize, (*page).size.rows as usize);
            (
                crate::page::layout_total_size(cap_above),
                crate::page::layout_total_size(cap_below),
            )
        };

        // Splitting moves the pinned row to the new page, so split one row lower
        // to keep it on this one.
        self.split(if bytes_above < bytes_below {
            // SAFETY: pin live.
            unsafe { pin.down(1).unwrap_or(pin) }
        } else {
            pin
        })
    }

    /// Split a page like [`PageList::split`] and keep the cursor valid. Always
    /// split through this when the page may be the cursor's. Port of `split`.
    fn split(&mut self, pin: Pin) -> Result<(), ()> {
        // SAFETY: cursor pin live.
        let old_cursor = unsafe { *self.cursor.page_pin };

        if self.pages.split(pin).is_err() {
            return Err(());
        }

        // Cursor didn't change nodes: done.
        // SAFETY: cursor pin live.
        let new_cursor = unsafe { *self.cursor.page_pin };
        if new_cursor.node == old_cursor.node {
            return Ok(());
        }

        // The cursor's style and hyperlink references are still on the old
        // page, which still exists. Restore the old pin so cursor_change_pin
        // migrates them.
        // SAFETY: cursor pin live, both before and after the move.
        unsafe {
            *self.cursor.page_pin = old_cursor;
            self.cursor_change_pin(new_cursor);
            self.refresh_cursor_pointers();
        }
        Ok(())
    }

    // ---- hyperlink caching ---------------------------------------------

    /// Start OSC 8 hyperlink state. Port of `startHyperlink`.
    #[allow(clippy::result_unit_err)]
    pub fn start_hyperlink(&mut self, uri: &[u8], id: Option<&[u8]>) -> Result<(), ()> {
        let link = Hyperlink {
            uri: uri.to_vec(),
            id: match id {
                Some(idb) => HyperlinkId::Explicit(idb.to_vec()),
                None => {
                    let v = self.cursor.hyperlink_implicit_id;
                    self.cursor.hyperlink_implicit_id =
                        self.cursor.hyperlink_implicit_id.wrapping_add(1);
                    HyperlinkId::Implicit(v)
                }
            },
        };

        let result = self.start_hyperlink_with_capacity(&link);
        if result.is_err() && id.is_none() {
            // No link has the number, so the next one gets it.
            self.cursor.hyperlink_implicit_id = self.cursor.hyperlink_implicit_id.wrapping_sub(1);
        }
        result
    }

    fn start_hyperlink_with_capacity(&mut self, link: &Hyperlink) -> Result<(), ()> {
        loop {
            match self.start_hyperlink_once(link) {
                Ok(()) => return Ok(()),
                Err(InsertHyperlinkError::StringsOutOfMemory) => {
                    // SAFETY: cursor pin live.
                    let node = unsafe { (*self.cursor.page_pin).node };
                    if self
                        .increase_capacity(node, Some(IncreaseCapacity::StringBytes))
                        .is_err()
                    {
                        return Err(());
                    }
                }
                Err(InsertHyperlinkError::SetOutOfMemory) => {
                    let node = unsafe { (*self.cursor.page_pin).node };
                    if self
                        .increase_capacity(node, Some(IncreaseCapacity::HyperlinkBytes))
                        .is_err()
                    {
                        return Err(());
                    }
                }
                Err(InsertHyperlinkError::SetNeedsRehash) => {
                    let node = unsafe { (*self.cursor.page_pin).node };
                    if self.increase_capacity(node, None).is_err() {
                        return Err(());
                    }
                }
            }
            self.assert_integrity();
        }
    }

    fn start_hyperlink_once(&mut self, source: &Hyperlink) -> Result<(), InsertHyperlinkError> {
        self.end_hyperlink();

        let insert_id = match &source.id {
            HyperlinkId::Explicit(idb) => HyperlinkInsertId::Explicit(idb),
            HyperlinkId::Implicit(v) => HyperlinkInsertId::Implicit(*v),
        };

        // SAFETY: cursor page live.
        let id = unsafe {
            let page = self.cursor_page();
            (*page).insert_hyperlink(&source.uri, insert_id)?
        };

        self.cursor.hyperlink = Some(Box::new(source.clone()));
        self.cursor.hyperlink_id = id;
        Ok(())
    }

    /// End OSC 8 hyperlink state. Idempotent. Port of `endHyperlink`.
    pub fn end_hyperlink(&mut self) {
        if self.cursor.hyperlink_id == 0 {
            debug_assert!(self.cursor.hyperlink.is_none());
            return;
        }
        // SAFETY: cursor page live; hyperlink_id valid in it.
        unsafe {
            let page = self.cursor_page();
            let mem = (*page).memory_mut();
            (*page)
                .hyperlink_set_mut()
                .release(mem, self.cursor.hyperlink_id);
        }
        self.cursor.hyperlink = None;
        self.cursor.hyperlink_id = 0;
    }

    // ---- scroll --------------------------------------------------------

    /// Scroll the viewport. Port of `scroll`.
    pub fn scroll(&mut self, behavior: Scroll) {
        self.kitty_images.mark_dirty();
        match behavior {
            Scroll::Active => self.pages.scroll(PageScroll::Active),
            Scroll::Top => self.pages.scroll(PageScroll::Top),
            Scroll::Pin(p) => self.pages.scroll(PageScroll::Pin(p)),
            Scroll::Row(v) => self.pages.scroll(PageScroll::Row(v)),
            Scroll::DeltaRow(v) => self.pages.scroll(PageScroll::DeltaRow(v)),
            Scroll::DeltaPrompt(v) => self.pages.scroll(PageScroll::DeltaPrompt(v)),
        }
        self.assert_integrity();
    }

    /// Scroll and clear; reset the cursor to the top. Port of `scrollClear`.
    pub fn scroll_clear(&mut self) {
        // Each new row can prune the oldest scrollback page. If that page held
        // the cursor, the page list moves the cursor pin to one that still
        // exists, and the cursor's references went with the old page.
        // SAFETY: the cursor pin is tracked, so it is live throughout.
        let old_node = unsafe { (*self.cursor.page_pin).node };
        self.pages.scroll_clear();
        if unsafe { (*self.cursor.page_pin).node } == old_node {
            self.cursor_reload();
        } else {
            // The moved pin is marked as garbage, but it is where the cursor
            // belongs.
            // SAFETY: as above.
            unsafe { (*self.cursor.page_pin).garbage = false };
            self.cursor_page_replaced();
        }
        self.kitty_images.mark_dirty();
        self.assert_integrity();
    }

    /// True if the viewport is at the bottom. Port of `viewportIsBottom`.
    pub fn viewport_is_bottom(&self) -> bool {
        self.pages.viewport_is_active()
    }

    /// Scroll the active area, keeping the cursor at the bottom. Port of
    /// `cursorDownScroll`. Precondition: cursor on the last active row.
    pub fn cursor_down_scroll(&mut self) {
        debug_assert_eq!(self.cursor.y, self.pages.rows() - 1);
        self.kitty_images.mark_dirty();

        if self.no_scrollback {
            if self.pages.rows() == 1 {
                // Single row: just clear it.
                // SAFETY: cursor row/page live.
                unsafe {
                    let page = self.cursor_page();
                    let cols = (*page).size.cols as usize;
                    let blank = self.blank_cell();
                    (*page).fill_cells(self.cursor.page_row, 0, cols, blank);
                    // Keep nothing (wrap state, semantic prompt) from the
                    // discarded content.
                    (*self.cursor.page_row).reset();
                }
                self.cursor_mark_dirty();
            } else {
                // eraseRow shifts everything below up (and moves the cursor pin
                // up by one, which we undo).
                // SAFETY: cursor pin live.
                let old_pin = unsafe { *self.cursor.page_pin };
                self.pages.erase_row(Point::active(0, 0));
                // SAFETY: cursor pin live; restore its position.
                unsafe {
                    *self.cursor.page_pin = old_pin;
                    self.refresh_cursor_pointers();
                }
            }
        } else {
            // SAFETY: cursor pin live.
            let old_pin = unsafe { *self.cursor.page_pin };
            let _ = self.pages.grow();

            // SAFETY: cursor pin live; down(1) is the row grow() just added.
            unsafe {
                if old_pin.node == (*self.cursor.page_pin).node {
                    let new_pin = (*self.cursor.page_pin).down(1).unwrap();
                    self.cursor_change_pin(new_pin);
                    self.refresh_cursor_pointers();
                } else {
                    // grow() pruned the page the cursor was on, which only
                    // happens with a single row. It moved the pin to the top
                    // left of the new page, so only x needs fixing up. The
                    // cursor's references went with the old page.
                    (*self.cursor.page_pin).x = self.cursor.x;
                    (*self.cursor.page_pin).garbage = false;
                    self.cursor_page_replaced();
                }

                // The new row is always dirty, and `grow` left it in the zero
                // state.
                (*self.cursor.page_row).mark_cleared();
            }
        }

        self.cursor_row_fill_background();
        self.assert_integrity();
    }

    /// Fill the blank cursor row exposed by scrolling with our background color,
    /// if we have one. Port of `cursorRowFillBackground`.
    fn cursor_row_fill_background(&mut self) {
        let blank = self.blank_cell();
        if blank.is_zero() {
            return;
        }
        // SAFETY: cursor page/row live.
        unsafe {
            let page = self.cursor_page();
            let cols = (*page).size.cols as usize;
            (*page).fill_cells(self.cursor.page_row, 0, cols, blank);
        }
    }

    /// Move down if not at the bottom, else scroll. Port of `cursorDownOrScroll`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn cursor_down_or_scroll(&mut self) {
        if self.cursor.y + 1 < self.pages.rows() {
            self.cursor_down(1);
        } else {
            self.cursor_down_scroll();
        }
    }

    /// Insert a blank row above the cursor: everything below the cursor shifts
    /// down by one and a new blank row appears at the cursor. Port of
    /// `cursorScrollAbove`. Creates scrollback (`grow`) rather than shifting the
    /// whole scrollback up.
    pub(crate) fn cursor_scroll_above(&mut self) {
        // We unconditionally mark the cursor row dirty because the cursor
        // always changes page rows here and that can force re-shaping.
        self.cursor_mark_dirty();

        // Bottom of the screen: use the specialized fast path.
        if self.cursor.y == self.pages.rows() - 1 {
            self.cursor_down_scroll();
            return;
        }

        // Logic below assumes at least one row that isn't moving.
        debug_assert!(self.cursor.y < self.pages.rows() - 1);

        // SAFETY: cursor pin live.
        let old_pin = unsafe { *self.cursor.page_pin };
        if self.pages.grow_node().is_some() {
            self.cursor_scroll_above_rotate();
        } else {
            // grow() didn't allocate a new page.
            // SAFETY: cursor pin live.
            let on_last = unsafe { (*self.cursor.page_pin).node } == self.pages.last_node();
            if on_last {
                // Fast path: all the rows we move are within one page.
                debug_assert_eq!(old_pin.node, unsafe { (*self.cursor.page_pin).node });
                // SAFETY: cursor pin live; down(1) valid (not on last row).
                unsafe {
                    *self.cursor.page_pin = (*self.cursor.page_pin).down(1).unwrap();
                    let pin = *self.cursor.page_pin;
                    let page: *mut Page = self.pages.node_page_ptr(pin.node);
                    let y = pin.y as usize;
                    let rows = (*page).size.rows as usize;
                    (*page).pause_integrity_checks(true);
                    self.pages.invalidate_node_layout(pin.node);
                    (*page).rotate_rows_once_right(y, rows);
                    (*page).pause_integrity_checks(false);
                    (*page).dirty = true;
                    let (row, cell) = pin.row_and_cell();
                    self.cursor.page_row = row;
                    self.cursor.page_cell = cell;
                }
            } else {
                // Didn't grow pages but cursor isn't on the last page: copy
                // rows across pages (slow path).
                self.cursor_scroll_above_rotate();
            }
        }

        self.cursor_row_fill_background();
        self.assert_integrity();
    }

    /// The cross-page rotate helper for [`Self::cursor_scroll_above`]. Port of
    /// `cursorScrollAboveRotate`.
    fn cursor_scroll_above_rotate(&mut self) {
        // SAFETY: cursor pin live; down(1) valid.
        let new = unsafe { (*self.cursor.page_pin).down(1).unwrap() };
        self.cursor_change_pin(new);

        // Go through each page following our pin, shift all rows down by one
        // and copy the last row of the previous page.
        // SAFETY: node chain live.
        unsafe {
            let cursor_node = (*self.cursor.page_pin).node;
            let mut current = self.pages.last_node();
            while current != cursor_node {
                let prev = (*current).prev;
                let prev_page: *mut Page = self.pages.node_page_ptr(prev);
                let cur_page: *mut Page = self.pages.node_page_ptr(current);
                let cur_rows = (*cur_page).size.rows as usize;

                (*cur_page).pause_integrity_checks(true);
                self.pages.invalidate_node_layout(current);
                (*cur_page).rotate_rows_once_right(0, cur_rows);
                (*cur_page).pause_integrity_checks(false);

                // Mark the page before the copy: if the copy splits it, the
                // split passes the flag on.
                (*cur_page).dirty = true;

                // Copy the last row of prev to the top of current. Making room
                // may replace or split `current`, but never the cursor page or
                // `prev`, and row 0 stays on the node right after `prev`.
                let src_row = (*prev_page).get_row((*prev_page).size.rows as usize - 1);
                let cols = self.pages.cols() as usize;
                self.clone_partial_row_grow_capacity(current, 0, prev_page, src_row, 0, cols);

                current = prev;
            }

            // current is the cursor page: rotate from the cursor row down and
            // clear the cursor row.
            debug_assert_eq!(current, (*self.cursor.page_pin).node);
            let cur_page: *mut Page = self.pages.node_page_ptr(current);
            let y = (*self.cursor.page_pin).y as usize;
            let cur_rows = (*cur_page).size.rows as usize;
            (*cur_page).pause_integrity_checks(true);
            self.pages.invalidate_node_layout(current);
            (*cur_page).rotate_rows_once_right(y, cur_rows);
            (*cur_page).pause_integrity_checks(false);

            let row = (*cur_page).get_row(y);
            let cols = (*cur_page).size.cols as usize;
            self.clear_cells_page(cur_page, row, 0, cols);
            // Keep nothing from the row whose content moved to the next page.
            (*row).reset();
            (*cur_page).dirty = true;

            // Refresh cursor caches after rotations.
            let (row, cell) = (*self.cursor.page_pin).row_and_cell();
            self.cursor.page_row = row;
            self.cursor.page_cell = cell;
        }
    }

    /// Scroll a full-width scroll region that ends at the cursor row up by one
    /// row. The cursor must sit on the region's bottom row. `limit` is the
    /// number of rows in the region above the cursor (region height minus one)
    /// and must be >= 1.
    ///
    /// The top row of the region is discarded (NOT moved into scrollback); all
    /// other region rows shift up by one and the cursor row becomes a blank row
    /// filled with the cursor's background color (as other scroll ops do). The
    /// cursor stays put on the new blank row; content outside the region is
    /// unmodified.
    ///
    /// This is a very hot path (a program on the alt screen using DECSTBM and
    /// scrolling via LF/IND), optimized for the common case where the whole
    /// region is within one page. Port of upstream `Screen.cursorScrollRegionUp`
    /// (77190bd02) — replaces the previous `PageList.eraseRowBounded` + cursor
    /// re-resolution + `manual_style_update` dance, whose per-scroll bookkeeping
    /// exceeded the actual row work.
    pub(crate) fn cursor_scroll_region_up(&mut self, limit: usize) {
        // A restored region can contain just one row. Clear it in place
        // without rotating rows or shifting any tracked pins.
        if limit == 0 {
            let blank = self.blank_cell();
            // SAFETY: the tracked cursor owns a live row on this page.
            unsafe {
                let page = &mut *self.cursor_page();
                page.fill_cells(self.cursor.page_row, 0, usize::from(page.size.cols), blank);
                (*self.cursor.page_row).reset();
                page.dirty = true;
            }
            return;
        }
        debug_assert!(self.cursor.y as usize >= limit);

        // If the region crosses a page boundary, take the slow path. Rare: the
        // active area must span multiple pages with the split inside the region.
        // SAFETY: cursor pin live.
        let pin_y = unsafe { (*self.cursor.page_pin).y as usize };
        if pin_y < limit {
            self.cursor_scroll_region_up_slow(limit);
            self.assert_integrity();
            return;
        }

        // Whether the blank cell we fill the vacated row with is a plain zero
        // cell (true unless the cursor has an SGR background set — see
        // blank_cell). Mirrors upstream cursorScrollRegionUp's `blank_is_zero`.
        let blank = self.blank_cell();
        let blank_is_zero = blank.is_zero();

        // Fast path: the whole region is in one page. Clear the top row and
        // rotate it down to the cursor row.
        // SAFETY: cursor pin live; the region is within one page (pin_y >=
        // limit), so `[top_y, pin_y]` are valid rows of that page.
        unsafe {
            let node = (*self.cursor.page_pin).node;
            let page: *mut Page = self.pages.node_page_ptr(node);
            let top_y = pin_y - limit;
            let cols = (*page).size.cols as usize;
            // The region is within one page, so its rows are next to each other.
            let top_row = self.cursor.page_row.sub(limit);
            debug_assert_eq!(top_row, (*page).get_row(top_y));
            let cells = (*top_row).cells().ptr((*page).mem());

            // Clear the erased (top) row.
            if blank_is_zero
                && !(*top_row).managed_memory()
                && !(*top_row).kitty_virtual_placeholder()
            {
                // Hot path: no managed memory (styles/graphemes/hyperlinks), no
                // kitty placeholder, and a zero blank, so a straight zero fill
                // of `cols` u64-sized cells is bit-identical to clear_cells —
                // the overwhelmingly common region-scroll case. Mirrors
                // upstream's `@memset(@as([]u64, ...), 0)`.
                std::ptr::write_bytes(cells, 0u8, cols);
            } else {
                // Generic clear: releases managed memory, recomputes row flags,
                // and fills with the blank (preserving the SGR background). The
                // blank carries no managed memory (per blank_cell), so fill_cells
                // is safe. Matches upstream cursorScrollRegionUp's clearCells.
                (*page).fill_cells(top_row, 0, cols, blank);
            }
            // The row becomes the new blank cursor row and must keep nothing
            // (wrap state, semantic prompt) from the discarded content.
            // Zig does not mark it blank, so a later erase marks it dirty.
            (*top_row).reset();

            // Rotate so the now-blank top row moves to the cursor (bottom) row
            // and every other region row shifts up by one.
            self.pages.invalidate_node_layout(node);
            (*page).rotate_rows_once_left(top_y, pin_y + 1);
            (*page).dirty = true;

            // Shift the viewport cache + tracked pins within the region. The
            // cursor pin is intentionally left where it is (region bottom).
            self.pages.shift_tracked_pins_region_up(
                node,
                top_y as CellCountInt,
                pin_y as CellCountInt,
                self.cursor.page_pin,
            );

            // The cursor pin and its Row are where they were, but the Row now
            // has the cells of the blank row.
            self.cursor.page_cell = cells.add((*self.cursor.page_pin).x.into());
        }
        self.assert_integrity();
    }

    /// Slow path for [`Self::cursor_scroll_region_up`]: the region spans
    /// multiple pages, so fall back to the generic `PageList` erase machinery.
    /// Port of upstream `Screen.cursorScrollRegionUpSlow`.
    fn cursor_scroll_region_up_slow(&mut self, limit: usize) {
        // eraseRowBounded moves our tracked cursor pin up by one (it is inside
        // the erased region), but we don't want that: the cursor stays put on
        // the new blank row at the region bottom. Keep the old pin and restore
        // it after, exactly like cursorDownScroll's no-scrollback case. Beyond
        // performance this matters for correctness: when the cursor is on the
        // first row of a page, eraseRowBounded moves the tracked pin to the
        // previous page, and moving it back via cursor_change_pin would migrate
        // the cursor style refcount from a page that never held it.
        // SAFETY: cursor pin live.
        let old_pin = unsafe { *self.cursor.page_pin };
        let region_top = self.cursor.y as u32 - limit as u32;
        self.pages
            .erase_row_bounded(Point::active(0, region_top), limit);

        // The page never changes, so the cursor's style ref stays valid and no
        // style accounting is needed; just restore the pin and refresh caches
        // (the row at the pin now holds the blank row).
        // SAFETY: cursor pin live.
        unsafe {
            *self.cursor.page_pin = old_pin;
            self.refresh_cursor_pointers();
        }

        self.cursor_row_fill_background();
    }

    /// Copy another cursor into this screen. The source cursor may be on any
    /// screen, but its x/y must be within our bounds. Port of `cursorCopy` (the
    /// `hyperlink = false` path used by alt-screen switching).
    pub(crate) fn cursor_copy(&mut self, other: &CursorCopy) {
        debug_assert!(other.x < self.pages.cols());
        debug_assert!(other.y < self.pages.rows());

        // End any active hyperlink on our cursor.
        self.end_hyperlink();

        // Adopt the other cursor's value state, but keep our own page pin, x/y,
        // and (old) style id so the old style is cleaned up in our own page.
        let old_style_id = self.cursor.style_id;
        self.cursor.style = other.style;
        self.cursor.protected = other.protected;
        self.cursor.pending_wrap = other.pending_wrap;
        self.cursor.cursor_style = other.cursor_style;
        self.cursor.semantic_content = other.semantic_content;
        // Copied prompt or input content can mark rows on this screen as prompts.
        if other.semantic_content != SemanticContent::Output {
            self.semantic_prompt.seen = true;
        }
        self.cursor.semantic_content_clear_eol = other.semantic_content_clear_eol;
        self.cursor.hyperlink_implicit_id = other.hyperlink_implicit_id;
        self.cursor.style_id = old_style_id;

        // Clean up our old style and load the other cursor's style.
        if self.manual_style_update().is_err() {
            self.cursor.style = Style::default();
            self.cursor.style_id = style::DEFAULT_ID;
        }

        // Move to the target location within our own screen.
        self.cursor_absolute(other.x, other.y);
        self.assert_integrity();
    }

    /// Reset the cursor row's soft-wrap state. Port of `cursorResetWrap`.
    pub(crate) fn cursor_reset_wrap(&mut self) {
        self.cursor.pending_wrap = false;

        // SAFETY: cursor row live.
        if !unsafe { (*self.cursor.page_row).wrap() } {
            return;
        }

        // This row does not wrap and the next row is not wrapped-to.
        // SAFETY: cursor row live.
        unsafe {
            (*self.cursor.page_row).set_wrap(false);
        }
        // SAFETY: cursor pin live.
        if let Some(next) = unsafe { (*self.cursor.page_pin).down(1) } {
            // SAFETY: next pin valid.
            unsafe {
                let (row, _) = next.row_and_cell();
                (*row).set_wrap_continuation(false);
            }
        }

        // If the last cell is a spacer head, clear it.
        // SAFETY: cursor page/row live.
        unsafe {
            let page = self.cursor_page();
            let cols = (*page).size.cols as usize;
            let base = (*self.cursor.page_row).cells().ptr((*page).mem());
            if (*base.add(cols - 1)).wide() == crate::page::Wide::SpacerHead {
                self.clear_cells_page(page, self.cursor.page_row, cols - 1, cols);
            }
        }
    }

    /// Handle boundary conditions when splitting cells at column `x`. Port of
    /// `splitCellBoundary`. `x` may be up to and including `cols` (the boundary
    /// to the right of the final cell).
    pub(crate) fn split_cell_boundary(&mut self, x: CellCountInt) {
        use crate::page::Wide;
        // SAFETY: cursor page live.
        let page = unsafe { self.cursor_page() };
        // SAFETY: page live.
        let cols = unsafe { (*page).size.cols };
        debug_assert!(x <= cols);

        // SAFETY: page/row/cursor pin live throughout.
        unsafe {
            (*page).pause_integrity_checks(true);
            let base = (*self.cursor.page_row).cells().ptr((*page).mem());

            // [ A B C D E F | ]  boundary between final cell and row end.
            if x == cols {
                if !(*self.cursor.page_row).wrap() {
                    (*page).pause_integrity_checks(false);
                    return;
                }
                if (*base.add(cols as usize - 1)).wide() == Wide::SpacerHead {
                    self.clear_cells_page(
                        page,
                        self.cursor.page_row,
                        cols as usize - 1,
                        cols as usize,
                    );
                }
                (*page).pause_integrity_checks(false);
                return;
            }

            // [ | A B C ... ] or [ A | B C ... ] and the row is a wrap
            // continuation: the first cell may be a wide cell whose spacer head
            // lives on the previous row.
            if (x == 0 || x == 1)
                && (*self.cursor.page_row).wrap_continuation()
                && (*base.add(0)).wide() == Wide::Wide
                && let Some(p_row) = (*self.cursor.page_pin).up(1)
            {
                let p_page: *mut Page = self.pages.node_page_ptr(p_row.node);
                let (prow, _) = p_row.row_and_cell();
                let p_cols = (*p_page).size.cols as usize;
                let p_base = (*prow).cells().ptr((*p_page).mem());
                if (*p_base.add(p_cols - 1)).wide() == Wide::SpacerHead {
                    self.clear_cells_page(p_page, prow, p_cols - 1, p_cols);
                    // Our callers only mark the cursor row.
                    p_row.mark_dirty();
                }
            }

            if x == 0 {
                (*page).pause_integrity_checks(false);
                return;
            }

            // [ ... X | Y ... ] boundary between two cells mid-row.
            debug_assert!(x > 0 && x < cols);
            match (*base.add(x as usize - 1)).wide() {
                Wide::SpacerHead => unreachable!("spacer head in the middle of a row"),
                Wide::Narrow | Wide::SpacerTail => {}
                Wide::Wide => {
                    self.clear_cells_page(
                        page,
                        self.cursor.page_row,
                        x as usize - 1,
                        x as usize + 1,
                    );
                }
            }
            (*page).pause_integrity_checks(false);
        }
    }

    // ---- clear / erase -------------------------------------------------

    /// Physically erase history. Port of `eraseHistory`.
    pub fn erase_history(&mut self, bl: Option<Point>) {
        // Placements in the erased rows go first, while their pins still
        // identify those rows.
        self.kitty_images.erase_history(&mut self.pages, bl);
        self.pages.erase_history(bl);
        self.cursor_reload();
        // The placements below the erased rows moved.
        self.kitty_images.mark_dirty();
        self.assert_integrity();
    }

    /// Set this screen's kitty-graphics image storage byte limit, evicting
    /// oldest images as needed to fit (or clearing all if `limit == 0`). Port
    /// of the per-screen `kitty_images.setLimit` call in
    /// `Terminal.setKittyGraphicsSizeLimit` (`Terminal.zig:3253`).
    pub fn set_kitty_image_storage_limit(&mut self, limit: usize) {
        self.kitty_images.set_limit(&mut self.pages, limit);

        // Zero disables the protocol. Upstream keeps the image being loaded in
        // its storage, so it is dropped with the rest.
        if limit == 0 {
            self.kitty_loading = None;
        }
    }

    /// Physically erase the active area from row `y`. Port of `eraseActive`.
    pub fn erase_active(&mut self, y: CellCountInt) {
        self.pages.erase_active(y);
        self.cursor_reload();
        self.kitty_images.mark_dirty();
        self.assert_integrity();
    }

    /// Clear a region of rows (bg-colored blanks). Port of `clearRows`.
    pub fn clear_rows(&mut self, tl: Point, bl: Option<Point>, protected: bool) {
        let blank = self.blank_cell();
        let mut it = self.pages.row_iterator(Direction::RightDown, tl, bl);
        // SAFETY: iterator yields valid pins into live pages.
        unsafe {
            while let Some(pin) = it.next() {
                let node = pin.node;
                let page: *mut Page = self.pages.node_page_ptr(node);
                let (row, _) = pin.row_and_cell();
                let cols = (*page).size.cols as usize;
                // Most rows are already empty when shells and `clear` redraw.
                // Their cells don't change, so they aren't marked dirty.
                if (*row).blank() && blank.is_zero() {
                    if !protected {
                        let dirty = (*row).dirty();
                        (*row).reset();
                        (*row).set_dirty(dirty);
                        (*row).set_blank(true);
                    }
                    continue;
                }
                if protected {
                    self.clear_unprotected_cells_page(page, row, 0, cols);
                    (*row).set_dirty(true);
                } else {
                    (*page).fill_cells(row, 0, cols, blank);
                    // Reset the row's layout/semantic metadata to default — port
                    // of ghostty `clearRows`' `row.* = .{ .cells = cells_offset }`.
                    // `fill_cells`/`clear_cells` already released the cell contents
                    // and recomputed the content flags (grapheme/styled/hyperlink);
                    // this clears the remaining bits. Leaving a stale `wrap` bit
                    // made reverse-wrap (mode 45) climb a row that ED had erased.
                    let blank_row = (*row).blank();
                    (*row).reset();
                    (*row).set_blank(blank_row);
                }
            }
        }
        self.assert_integrity();
    }

    /// Clear cells `[left, end)` of a row with the bg-blank. Port of `clearCells`
    /// (the release work lives in `Page::fill_cells`).
    ///
    /// # Safety
    /// `page`/`row` live; `[left, end)` in bounds.
    pub(crate) unsafe fn clear_cells_page(
        &self,
        page: *mut Page,
        row: *mut crate::page::Row,
        left: usize,
        end: usize,
    ) {
        let blank = self.blank_cell();
        unsafe {
            (*page).fill_cells(row, left, end, blank);
        }
    }

    /// Clear only unprotected cells within `[left, end)`. Port of
    /// `clearUnprotectedCells`.
    ///
    /// # Safety
    /// `page`/`row` live; range in bounds.
    pub(crate) unsafe fn clear_unprotected_cells_page(
        &self,
        page: *mut Page,
        row: *mut crate::page::Row,
        left: usize,
        end: usize,
    ) {
        unsafe {
            let cells = (*page).get_cells(row);
            let base = cells.cast::<Cell>();
            let mut x0 = left;
            while x0 < end {
                while (*base.add(x0)).protected() {
                    x0 += 1;
                    if x0 >= end {
                        return;
                    }
                }
                let mut x1 = x0 + 1;
                while x1 < end && !(*base.add(x1)).protected() {
                    x1 += 1;
                }
                self.clear_cells_page(page, row, x0, x1);
                x0 = x1;
            }
        }
    }

    // ---- semantic content ----------------------------------------------

    /// Set the cursor's semantic content. Port of `cursorSetSemanticContent`.
    pub fn cursor_set_semantic_content(&mut self, t: SemanticContentSet) {
        match t {
            SemanticContentSet::Output => {
                self.cursor.semantic_content = SemanticContent::Output;
                self.cursor.semantic_content_clear_eol = false;
            }
            SemanticContentSet::Input { clear_eol } => {
                // Rows that follow are marked as prompt continuations on
                // linefeed (see `Terminal::index`).
                self.semantic_prompt.seen = true;
                self.cursor.semantic_content = SemanticContent::Input;
                self.cursor.semantic_content_clear_eol = clear_eol;
            }
            SemanticContentSet::Prompt(kind) => {
                self.semantic_prompt.seen = true;
                self.cursor.semantic_content = SemanticContent::Prompt;
                self.cursor.semantic_content_clear_eol = false;
                let sp = match kind {
                    PromptKind::Initial | PromptKind::Right => RowSemanticPrompt::Prompt,
                    PromptKind::Continuation | PromptKind::Secondary => {
                        RowSemanticPrompt::PromptContinuation
                    }
                };
                // SAFETY: cursor row live.
                unsafe {
                    (*self.cursor.page_row).set_semantic_prompt(sp);
                }
            }
        }
    }

    // ---- selection -----------------------------------------------------

    /// The current selection, if there is one. Port of `Screen.selection`.
    ///
    /// The result is where the selection is now. It does not follow later changes.
    pub fn selection(&self) -> Option<Selection> {
        self.selection.as_ref()?.get(&self.pages)
    }

    /// Set the selection, which then follows the text as the screen changes.
    /// `None` clears it, and so does a selection that is not on this screen.
    /// Port of `select`.
    ///
    /// The Zig version threads `Allocator.Error`; the Rust pin model is
    /// infallible-alloc, so this cannot fail.
    pub fn select(&mut self, sel: Option<Selection>) {
        let sel = sel.and_then(|sel| TrackedSelection::new(sel, &mut self.pages));
        self.clear_selection();
        if sel.is_some() {
            self.selection = sel;
            self.dirty.selection = true;
        }
    }

    /// Same as `select(None)` but can't fail. Port of `clearSelection`.
    pub fn clear_selection(&mut self) {
        if let Some(sel) = self.selection.take() {
            sel.untrack(&mut self.pages);
            self.dirty.selection = true;
        }
    }

    /// The selection for all contents on the screen, whitespace-trimmed, or
    /// `None` if the screen is empty. Port of `selectAll`.
    pub fn select_all(&self) -> Option<Selection> {
        const WHITESPACE: [u32; 3] = [0, ' ' as u32, '\t' as u32];

        let start = {
            let mut it = self
                .pages
                .cell_iterator(Direction::RightDown, Point::screen(0, 0), None);
            let mut found = None;
            // SAFETY: iterator yields valid pins into live pages.
            unsafe {
                while let Some(p) = it.next() {
                    let cell = *p.row_and_cell().1;
                    if !cell.has_text() {
                        continue;
                    }
                    if WHITESPACE.contains(&cell.codepoint()) {
                        continue;
                    }
                    found = Some(p);
                    break;
                }
            }
            found?
        };

        let end = {
            let mut it = self
                .pages
                .cell_iterator(Direction::LeftUp, Point::screen(0, 0), None);
            let mut found = None;
            // SAFETY: iterator yields valid pins into live pages.
            unsafe {
                while let Some(p) = it.next() {
                    let cell = *p.row_and_cell().1;
                    if !cell.has_text() {
                        continue;
                    }
                    if WHITESPACE.contains(&cell.codepoint()) {
                        continue;
                    }
                    found = Some(p);
                    break;
                }
            }
            found?
        };

        Some(Selection::init(start, end, false))
    }

    /// Select the nearest word to `start` that lies between `start` and `end`
    /// (inclusive), walking cell-by-cell from `start` toward `end`. Because it
    /// selects "nearest to `start`", `start` may be before *or* after `end`.
    /// `boundary_codepoints` is passed through to [`Screen::select_word`].
    /// Port of `selectWordBetween`.
    pub fn select_word_between(
        &self,
        start: Pin,
        end: Pin,
        boundary_codepoints: &[u32],
    ) -> Option<Selection> {
        let (start, end) = (self.pages.find_pin(start)?, self.pages.find_pin(end)?);
        // SAFETY: both pins are in this screen, and so is every pin between them
        // that the iterator returns.
        unsafe {
            let dir = if start.before(end) {
                Direction::RightDown
            } else {
                Direction::LeftUp
            };
            let mut it = start.cell_iterator(dir, Some(end));
            while let Some(pin) = it.next() {
                // Boundary conditions (defensive, mirroring upstream: the
                // bounded iterator already stops at `end`).
                match dir {
                    Direction::RightDown => {
                        if end.before(pin) {
                            return None;
                        }
                    }
                    Direction::LeftUp => {
                        if pin.before(end) {
                            return None;
                        }
                    }
                }

                // If we found a word, then return it.
                if let Some(sel) = Self::word_at(pin, boundary_codepoints) {
                    return Some(sel);
                }
            }
        }
        None
    }

    /// Select the word under `pin`. A word is a consecutive run of cells that
    /// are exclusively whitespace/boundary or exclusively non-boundary. Spans
    /// soft-wraps. `None` if the cell is empty or `pin` is not on this screen.
    /// Port of `selectWord`.
    pub fn select_word(&self, pin: Pin, boundary_codepoints: &[u32]) -> Option<Selection> {
        let pin = self.pages.find_pin(pin)?;
        // SAFETY: the pin was just found in this screen, which stays borrowed.
        unsafe { Self::word_at(pin, boundary_codepoints) }
    }

    /// [`Screen::select_word`] without the check, which walks the pages.
    ///
    /// # Safety
    /// `pin` must be in bounds on a live page, and its list must not change
    /// during the call.
    unsafe fn word_at(pin: Pin, boundary_codepoints: &[u32]) -> Option<Selection> {
        // SAFETY: the caller gives a live pin, and the iterators only return live
        // ones.
        let (start, end) = unsafe {
            let is_boundary = |cp: u32| boundary_codepoints.contains(&cp);
            let expected = is_boundary(select_word_codepoint(pin)?);
            let in_word =
                |p| select_word_codepoint(p).is_some_and(|cp| is_boundary(cp) == expected);
            // Only cross into the next row if this one wraps.
            let ends_line =
                |p: Pin| p.x == (*p.node).data.size.cols - 1 && !(*p.row_and_cell().0).wrap();

            let mut end = pin;
            let mut it = pin.cell_iterator(Direction::RightDown, None);
            it.next(); // Skip the start.
            while !ends_line(end)
                && let Some(p) = it.next()
                && in_word(p)
            {
                end = p;
            }

            let mut start = pin;
            let mut it = pin.cell_iterator(Direction::LeftUp, None);
            it.next(); // Skip the start.
            while let Some(p) = it.next()
                && !ends_line(p)
                && in_word(p)
            {
                start = p;
            }
            (start, end)
        };

        Some(Selection::init(start, end, false))
    }

    /// Select the command output under `pin`, delimited by shell-integration
    /// semantic prompts. `None` if the point is not on output or not on this
    /// screen. Port of `selectOutput`.
    pub fn select_output(&self, pin: Pin) -> Option<Selection> {
        let pin = self.pages.find_pin(pin)?;
        // SAFETY: pin valid.
        let cell = unsafe { *pin.row_and_cell().1 };
        if cell.semantic_content() != SemanticContent::Output {
            return None;
        }

        // Find the prompt whose output we'll be capturing.
        // SAFETY: pin valid; nodes live.
        let prompt_pin = unsafe {
            let mut it = pin.prompt_iterator(Direction::LeftUp);
            match it.next() {
                Some(p) => p,
                None => {
                    // No prompt above: capture all output up to the next prompt.
                    let mut it = pin.prompt_iterator(Direction::RightDown);
                    let next = it.next()?;

                    let start_pin = self.pages.get_top_left(Tag::Screen);
                    let mut end_pin = next.up(1)?;
                    end_pin.x = (*end_pin.node).data.size.cols - 1;
                    let mut cell_it = end_pin.cell_iterator(Direction::LeftUp, Some(start_pin));
                    while let Some(p) = cell_it.next() {
                        let c = *p.row_and_cell().1;
                        end_pin = p;
                        if c.has_text() {
                            break;
                        }
                    }
                    return Some(Selection::init(start_pin, end_pin, false));
                }
            }
        };

        // Grab our content via the semantic-content highlighter.
        let mut hl = self
            .pages
            .highlight_semantic_content(prompt_pin, SemanticContent::Output)?;

        // Trim trailing whitespace.
        // SAFETY: hl pins valid; nodes live.
        unsafe {
            let mut cell_it = hl.end.cell_iterator(Direction::LeftUp, Some(hl.start));
            while let Some(p) = cell_it.next() {
                let c = *p.row_and_cell().1;
                hl.end = p;
                if c.has_text() {
                    break;
                }
            }
        }

        Some(Selection::init(hl.start, hl.end, false))
    }

    /// Select the line under `opts.pin`, across soft-wraps, trimming leading and
    /// trailing whitespace. Respects semantic-prompt boundaries (any content
    /// change is a boundary — issue #1329). `None` if the pin is not on this
    /// screen. Port of `selectLine`.
    pub fn select_line(&self, opts: SelectLine) -> Option<Selection> {
        let pin = self.pages.find_pin(opts.pin)?;
        let opts = SelectLine { pin, ..opts };
        // The semantic-prompt state of the clicked cell, if boundary tracking is on.
        // SAFETY: pin valid.
        let semantic_prompt_state: Option<SemanticContent> = if opts.semantic_prompt_boundary {
            Some(unsafe { (*opts.pin.row_and_cell().1).semantic_content() })
        } else {
            None
        };

        // The real start of the row is the first row in the soft-wrap.
        // SAFETY: pin valid; nodes live throughout.
        let start_pin: Pin = unsafe {
            let mut it = opts.pin.row_iterator(Direction::LeftUp, None);
            let mut it_prev = it.next().unwrap(); // skip self

            // Check the current row for semantic boundaries before the click.
            let mut found: Option<Pin> = None;
            if let Some(v) = semantic_prompt_state {
                let (row, _) = it_prev.row_and_cell();
                let cells = &*(*it_prev.node).data.get_cells(row);
                // Scan backwards from clicked position to find where content starts.
                for i in 0..=opts.pin.x {
                    let x_rev = opts.pin.x - i;
                    if cells[x_rev as usize].semantic_content() != v {
                        let mut copy = it_prev;
                        copy.x = x_rev + 1;
                        found = Some(copy);
                        break;
                    }
                }
            }

            if let Some(p) = found {
                p
            } else {
                let mut result: Option<Pin> = None;
                'walk: while let Some(p) = it.next() {
                    let (row, _) = p.row_and_cell();

                    if !(*row).wrap() {
                        let mut copy = it_prev;
                        copy.x = 0;
                        result = Some(copy);
                        break 'walk;
                    }

                    if let Some(v) = semantic_prompt_state {
                        // Check every cell in this row in reverse (going up/back).
                        let cells = &*(*p.node).data.get_cells(row);
                        for x in 0..cells.len() {
                            let x_rev = cells.len() - 1 - x;
                            if cells[x_rev].semantic_content() != v {
                                result = Some(it_prev);
                                break 'walk;
                            }
                            it_prev = p;
                            it_prev.x = x_rev as CellCountInt;
                        }
                        continue;
                    }

                    it_prev = p;
                }
                match result {
                    Some(p) => p,
                    None => {
                        let mut copy = it_prev;
                        copy.x = 0;
                        copy
                    }
                }
            }
        };

        // The real end of the row is the final row in the soft-wrap.
        // SAFETY: pin valid; nodes live throughout.
        let end_pin: Pin = unsafe {
            let mut it = opts.pin.row_iterator(Direction::RightDown, None);
            let mut result: Option<Pin> = None;
            'walk: while let Some(p) = it.next() {
                let (row, _) = p.row_and_cell();

                if let Some(v) = semantic_prompt_state {
                    let cells = &*(*p.node).data.get_cells(row);

                    // If this is our pin row we can start from our x because
                    // the start_pin logic already found the real start.
                    let start_offset = if p.node == opts.pin.node && p.y == opts.pin.y {
                        opts.pin.x as usize
                    } else {
                        0
                    };

                    // Zero case: if the first col doesn't match, we end at the
                    // end of the prior row (unless this is the first row).
                    if start_offset == 0
                        && cells[0].semantic_content() != v
                        && let Some(mut prev) = p.up(1)
                    {
                        // End at the prior row's last column, using THAT row's
                        // page width — `prev` may live on a narrower page than
                        // `p` mid-reflow, so `p.node.cols()` could be out of
                        // bounds. Port of upstream fa8cae88b.
                        prev.x = (*prev.node).data.size.cols - 1;
                        result = Some(prev);
                        break 'walk;
                    }

                    // For every other case, we end at the prior cell.
                    for (x, cell) in cells.iter().enumerate().skip(start_offset) {
                        if cell.semantic_content() != v {
                            let mut copy = p;
                            copy.x = (x - 1) as CellCountInt;
                            result = Some(copy);
                            break 'walk;
                        }
                    }
                }

                if !(*row).wrap() {
                    let mut copy = p;
                    copy.x = (*p.node).data.size.cols - 1;
                    result = Some(copy);
                    break 'walk;
                }
            }
            result?
        };

        // Go forward from the start to find the first non-whitespace char.
        // SAFETY: pins valid; nodes live.
        let start: Pin = match opts.whitespace {
            None => start_pin,
            Some(whitespace) => unsafe {
                let mut it = start_pin.cell_iterator(Direction::RightDown, Some(end_pin));
                let mut result: Option<Pin> = None;
                while let Some(p) = it.next() {
                    // The iterator only limits the row, so bound the column too.
                    if end_pin.before(p) {
                        return None;
                    }
                    let cell = *p.row_and_cell().1;
                    if !cell.has_text() {
                        continue;
                    }
                    if whitespace.contains(&cell.codepoint()) {
                        continue;
                    }
                    result = Some(p);
                    break;
                }
                result?
            },
        };

        // Go backward from the end to find the first non-whitespace char.
        // SAFETY: pins valid; nodes live.
        let end: Pin = match opts.whitespace {
            None => end_pin,
            Some(whitespace) => unsafe {
                let mut it = end_pin.cell_iterator(Direction::LeftUp, Some(start_pin));
                let mut result: Option<Pin> = None;
                while let Some(p) = it.next() {
                    let cell = *p.row_and_cell().1;
                    if !cell.has_text() {
                        continue;
                    }
                    if whitespace.contains(&cell.codepoint()) {
                        continue;
                    }
                    result = Some(p);
                    break;
                }
                result?
            },
        };

        Some(Selection::init(start, end, false))
    }

    /// Returns an iterator over the soft-wrapped lines starting from `start`.
    /// Port of `lineIterator`.
    pub fn line_iterator(&self, start: Pin) -> LineIterator<'_> {
        LineIterator {
            screen: self,
            current: Some(start),
        }
    }

    /// The raw text of a selection, soft-wrap-unwrapped. Port of
    /// `selectionString`.
    ///
    /// Implemented locally over the plain-text machinery (no `ScreenFormatter`):
    /// this is a single-pass port of the `.plain`/`unwrap=true` emit in
    /// `formatter.zig` restricted to the selection region. Trailing blank lines
    /// are always dropped; trailing whitespace on text rows is dropped only when
    /// `trim` is set; empty cells accumulate as blanks and are only materialized
    /// once real text follows (carrying across soft-wraps). The optional
    /// `StringMap`/pin-map argument (used only by search) is not part of this
    /// surface and is deferred with the formatter — see
    /// `docs/analysis/selection.md`.
    ///
    /// Empty if the selection is not on this screen.
    pub fn selection_string(&self, sel: &Selection, trim: bool) -> String {
        use crate::page::Wide;

        let Some(sel) = sel.validated(&self.pages) else {
            return String::new();
        };

        // Order the selection into a forward (tl -> br) selection and resolve the
        // region's screen coordinates.
        let tl_pin = sel.top_left(&self.pages);
        let br_pin = sel.bottom_right(&self.pages);
        let start_pt = self.pages.point_from_pin(Tag::Screen, tl_pin).unwrap();
        let br = self
            .pages
            .point_from_pin(Tag::Screen, br_pin)
            .unwrap()
            .coord;
        let start_x = start_pt.coord.x;
        let mut end_x = br.x;
        let mut br_pin = br_pin;
        let rectangle = sel.rectangle;
        let cols = self.pages.cols();

        // Edge case (port of formatter.zig:908-929): if the end falls on a
        // spacer_head and we're unwrapping (non-rectangle), move the end to the
        // start of the next row so the wrapped wide char is emitted.
        if !rectangle {
            // SAFETY: br_pin valid.
            let end_cell = unsafe { *br_pin.row_and_cell().1 };
            if end_cell.wide() == crate::page::Wide::SpacerHead {
                // SAFETY: br_pin node chain live.
                if let Some(next) = unsafe { br_pin.down(1) } {
                    br_pin = next;
                    br_pin.x = 0;
                    end_x = 0;
                }
            }
        }

        let mut out = String::new();
        let mut blank_rows: usize = 0;
        let mut blank_cells: usize = 0;

        // Iterate rows tl..br in screen order.
        let br_pt = self.pages.point_from_pin(Tag::Screen, br_pin).unwrap();
        let mut row_it = self
            .pages
            .row_iterator(Direction::RightDown, start_pt, Some(br_pt));

        // SAFETY: iterator yields valid pins into live pages.
        unsafe {
            // Track whether the current row is the last row of the region so
            // end_x applies. We compare against br by pin identity.
            while let Some(row_pin) = row_it.next() {
                let is_last = row_pin.node == br_pin.node && row_pin.y == br_pin.y;
                let is_first = row_pin.node == tl_pin.node && row_pin.y == tl_pin.y;

                let (row, _) = row_pin.row_and_cell();
                let page = self.pages.node_data(row_pin.node);
                let cells_ptr = page.get_cells(row);
                let base = cells_ptr.cast::<Cell>();
                let row_cols = page.size.cols;

                // Determine the x range for this row (port of `cells_subset`).
                let row_end_x: usize = if rectangle || is_last {
                    end_x as usize + 1
                } else {
                    row_cols as usize
                };
                let row_start_x: usize = if start_x > 0 && (rectangle || is_first) {
                    match (*base.add(start_x as usize)).wide() {
                        // Include the prior cell to get the full wide char.
                        Wide::SpacerTail => start_x as usize - 1,
                        // Spacer head on the first row: skip this whole row.
                        Wide::SpacerHead => continue,
                        Wide::Narrow | Wide::Wide => start_x as usize,
                    }
                } else {
                    0
                };

                // If this row is blank, accumulate and move on.
                let subset =
                    std::slice::from_raw_parts(base.add(row_start_x), row_end_x - row_start_x);
                if !Cell::has_text_any(subset) {
                    blank_rows += 1;
                    continue;
                }

                // Flush accumulated blank rows as newlines.
                for _ in 0..blank_rows {
                    out.push('\n');
                }
                blank_rows = 0;

                // A non-wrapped row (or no-unwrap) queues a trailing newline.
                if !(*row).wrap() {
                    blank_rows += 1;
                }
                // Reset blank-cell run unless this row continues a soft-wrap.
                if !(*row).wrap_continuation() {
                    blank_cells = 0;
                }

                for x in row_start_x..row_end_x {
                    let cell = *base.add(x);
                    match cell.wide() {
                        Wide::Narrow | Wide::Wide => {}
                        Wide::SpacerHead | Wide::SpacerTail => continue,
                    }

                    // Accumulate blanks (empty cells always; trailing spaces when
                    // trimming) until real text appears.
                    if !cell.has_text() {
                        blank_cells += 1;
                        continue;
                    }
                    if cell.codepoint() == ' ' as u32 && trim {
                        blank_cells += 1;
                        continue;
                    }

                    // Real text: flush pending blank cells as spaces first.
                    if blank_cells > 0 {
                        for _ in 0..blank_cells {
                            out.push(' ');
                        }
                        blank_cells = 0;
                    }

                    // Write the codepoint + any grapheme.
                    let cp = cell.codepoint();
                    if let Some(ch) = char::from_u32(cp) {
                        out.push(ch);
                    }
                    if cell.has_grapheme()
                        && let Some(slice) = page.lookup_grapheme(base.add(x))
                    {
                        out.extend((*slice).iter().filter_map(|&g| char::from_u32(g)));
                    }
                }
            }
        }

        // `blank_rows`/`blank_cells` left over are trailing and dropped.
        let _ = cols;
        out
    }

    // ---- resize --------------------------------------------------------

    /// Resize the screen (rows/cols bigger or smaller, optional reflow). Port of
    /// `resize`.
    pub fn resize(&mut self, opts: Resize) {
        self.kitty_images.mark_dirty();

        // Find the start of the prompt that the shell will redraw before the
        // resize, because reflow can split and join the marked rows. The
        // tracked pin follows the row through it.
        let reflows = opts.reflow && opts.cols != self.pages.cols();
        let prompt_pin = self
            .prompt_redraw_start(opts.prompt_redraw, reflows)
            .map(|pin| self.pages.track_pin(pin));

        // Keep an extra reference to the cursor's style and hyperlink during the
        // resize, so that releasing the cursor's own can't delete the entries.
        // SAFETY: the cursor's page is live and holds a reference to both.
        let (cursor_node, cursor_serial) = unsafe {
            let node = (*self.cursor.page_pin).node;
            (node, (*node).serial())
        };
        let cursor_style_id = self.cursor.style_id;
        let cursor_hyperlink_id = self.cursor.hyperlink_id;
        // SAFETY: as above.
        unsafe {
            let page = self.cursor_page();
            let mem = (*page).memory_mut();
            if cursor_style_id != style::DEFAULT_ID {
                (*page).styles().use_id(mem, cursor_style_id);
            }
            if cursor_hyperlink_id != 0 {
                (*page).hyperlink_set_mut().use_id(mem, cursor_hyperlink_id);
            }
        }

        // Release the cursor style while resizing (the cursor may land on a
        // different page); restore it after.
        let cursor_style = self.cursor.style;
        self.cursor.style = Style::default();
        let _ = self.manual_style_update();

        // Release the cursor hyperlink from the old page (keep the heap copy).
        let cursor_hyperlink = self.cursor.hyperlink.take();
        if self.cursor.hyperlink_id != 0 {
            // SAFETY: cursor page live; id valid.
            unsafe {
                let page = self.cursor_page();
                let mem = (*page).memory_mut();
                (*page)
                    .hyperlink_set_mut()
                    .release(mem, self.cursor.hyperlink_id);
            }
            self.cursor.hyperlink_id = 0;
        }

        // Track a pin for the saved cursor so its x/y reflows too.
        let saved_cursor_pin: Option<*mut Pin> = self.saved_cursor.as_ref().and_then(|sc| {
            self.pages
                .pin(Point::active(sc.x, sc.y as u32))
                .map(|pin| self.pages.track_pin(pin))
        });

        // Perform the resize.
        let blank = prompt_pin.map(|p| ResizeBlank {
            start: p,
            extent: match opts.prompt_redraw {
                Redraw::True => BlankExtent::ToBottom,
                Redraw::Last | Redraw::False => BlankExtent::Line,
            },
        });
        self.pages.resize_with_options(
            PageResize {
                cols: Some(opts.cols),
                rows: Some(opts.rows),
                reflow: opts.reflow,
                cursor: Some(ResizeCursor {
                    x: self.cursor.x,
                    y: self.cursor.y,
                    pin: Some(self.cursor.page_pin),
                }),
            },
            opts.pull_scrollback,
            blank,
        );

        // No scrollback: PageList keeps a page of history; erase it.
        if self.no_scrollback {
            self.pages.erase_history(None);
        }

        // Full reload so all cursor state is correct. Erasing history marks a
        // cursor pin in the erased rows as garbage, but the cursor stays live
        // wherever the pin moved to.
        self.cursor_reload();
        // SAFETY: the cursor pin is tracked, so it is live.
        unsafe { (*self.cursor.page_pin).garbage = false };

        // If the resize moved a cursor with a pending wrap away from the right
        // edge, advance to the next cell instead of wrapping on the next print.
        if self.cursor.pending_wrap && self.cursor.x != opts.cols - 1 {
            self.cursor.pending_wrap = false;
            self.cursor_right(1);
        }

        // Clear the prompt before the cursor style is restored, so the cleared
        // cells get the default style.
        if let Some(p) = prompt_pin {
            // SAFETY: p is tracked, so it is live.
            self.clear_prompt_for_redraw(unsafe { *p }, opts.prompt_redraw);
            self.pages.untrack_pin(p);
        }

        // Fix up the saved-cursor pin's x/y.
        if let Some(p) = saved_cursor_pin {
            // SAFETY: p is a live tracked pin.
            let pin = unsafe { *p };
            if let Some(sc) = self.saved_cursor.as_mut() {
                if let Some(pt) = self.pages.point_from_pin(Tag::Active, pin) {
                    sc.x = pt.coord.x;
                    sc.y = pt.coord.y as CellCountInt;
                    if sc.pending_wrap && sc.x != opts.cols - 1 {
                        sc.pending_wrap = false;
                        sc.x += 1;
                    }
                } else {
                    sc.x = 0;
                    sc.y = 0;
                    sc.pending_wrap = false;
                }
            }
            self.pages.untrack_pin(p);
        }

        // Restore the cursor style.
        self.cursor.style = cursor_style;
        if self.manual_style_update().is_err() {
            self.cursor.style = Style::default();
            self.cursor.style_id = 0;
        }

        // Re-add the hyperlink if we had one.
        if let Some(link) = cursor_hyperlink {
            let id = link.explicit_id().map(|s| s.to_vec());
            let _ = self.start_hyperlink(&link.uri, id.as_deref());
        }

        // If the cursor's page survived, it still has the extra references. If
        // not, they went with it. The node's address alone doesn't tell, because
        // a new node can reuse it.
        // SAFETY: the cursor pin is live, and the page is the one that got the
        // references.
        unsafe {
            let node = (*self.cursor.page_pin).node;
            if node == cursor_node && (*node).serial() == cursor_serial {
                let page = self.cursor_page();
                let mem = (*page).memory_mut();
                if cursor_style_id != style::DEFAULT_ID {
                    (*page).styles().release(mem, cursor_style_id);
                }
                if cursor_hyperlink_id != 0 {
                    (*page)
                        .hyperlink_set_mut()
                        .release(mem, cursor_hyperlink_id);
                }
            }
        }

        self.assert_integrity();
    }

    /// The first row of the prompt that the shell will redraw after a resize, or
    /// `None` if the cursor isn't at a prompt. With `Last` that is the line the
    /// cursor is on, which a reflow may have wrapped over several rows. With
    /// `True` it is the first row of the whole prompt. Port of
    /// `promptRedrawStart`.
    fn prompt_redraw_start(&self, redraw: Redraw, reflows: bool) -> Option<Pin> {
        // This checks the cursor rather than the row, because some shells (e.g.
        // Nu) mark the input but not its continuation lines.
        if self.cursor.semantic_content == SemanticContent::Output {
            return None;
        }

        // SAFETY: the cursor pin is live, and so is every row above it.
        unsafe {
            match redraw {
                Redraw::False => None,
                Redraw::Last => {
                    let mut pin = (*self.cursor.page_pin).left(self.cursor.x as usize);
                    while reflows && (*pin.row_and_cell().0).wrap_continuation() {
                        // The row above can be output that wrapped onto the
                        // prompt's row, which the shell won't redraw.
                        let Some(up) = pin.up(1) else { break };
                        if (*up.row_and_cell().0).semantic_prompt() == RowSemanticPrompt::None {
                            break;
                        }
                        pin = up;
                    }
                    Some(pin)
                }
                Redraw::True => (*self.cursor.page_pin)
                    .prompt_iterator(Direction::LeftUp)
                    .next()
                    .or_else(|| {
                        self.kitty_images.log.warn(
                            "screen",
                            format_args!(
                                "cursor on prompt line but promptIterator found no prompt"
                            ),
                        );
                        None
                    }),
            }
        }
    }

    /// Clear the prompt that starts at `start`, as returned by
    /// [`Self::prompt_redraw_start`]. The rows are kept, because the shell
    /// expects the space to be there. Port of `clearPromptForRedraw`.
    fn clear_prompt_for_redraw(&mut self, start: Pin, redraw: Redraw) {
        // SAFETY: `start` is live, and the iterator yields live pins.
        unsafe {
            let mut it = start.row_iterator(Direction::RightDown, None);
            while let Some(pin) = it.next() {
                let (row, _) = pin.row_and_cell();
                let page = self.pages.node_page_ptr(pin.node);
                let cols = (*page).size.cols as usize;
                self.clear_cells_page(page, row, 0, cols);
                if redraw == Redraw::Last {
                    break;
                }
            }
        }
    }

    /// Append a codepoint to `cell` as grapheme data, growing grapheme capacity
    /// on OOM and re-homing `cell` after any capacity adjustment. Port of
    /// `Screen.appendGrapheme`. `cell` must be in the cursor's current row.
    pub(crate) fn append_grapheme(&mut self, cell: *mut Cell, cp: u32) -> Result<(), ()> {
        // SAFETY: cell in the cursor row; cursor pointers live.
        unsafe {
            let page = self.cursor_page();
            if (*page)
                .append_grapheme(self.cursor.page_row, cell, cp)
                .is_ok()
            {
                (*page).assert_integrity();
                return Ok(());
            }

            // Compute the cell's column index relative to the cursor so we can
            // re-derive the (possibly moved) pointer after growing capacity.
            let zero = self.cursor.page_cell.sub(self.cursor.x as usize);
            let cell_idx = cell.offset_from(zero) as usize;

            let node = (*self.cursor.page_pin).node;
            if self
                .increase_capacity(node, Some(IncreaseCapacity::GraphemeBytes))
                .is_err()
            {
                return Err(());
            }

            // Re-derive the cell pointer from the reloaded cursor pointers.
            use std::cmp::Ordering;
            let reloaded = match cell_idx.cmp(&(self.cursor.x as usize)) {
                Ordering::Equal => self.cursor.page_cell,
                Ordering::Less => self.cursor.page_cell.sub(self.cursor.x as usize - cell_idx),
                Ordering::Greater => self.cursor.page_cell.add(cell_idx - self.cursor.x as usize),
            };

            let page = self.cursor_page();
            if (*page)
                .append_grapheme(self.cursor.page_row, reloaded, cp)
                .is_err()
            {
                return Err(());
            }
            (*page).assert_integrity();
        }
        Ok(())
    }

    /// Set the current hyperlink on the current cell, growing the page if its
    /// hyperlink map is full. Growing replaces the page, so any row or cell
    /// pointer the caller holds may be stale afterwards. Port of
    /// `cursorSetHyperlink`.
    pub(crate) fn cursor_set_hyperlink(&mut self) -> Result<(), ()> {
        debug_assert!(self.cursor.hyperlink_id != 0);
        loop {
            // SAFETY: capacity growth reloads the cursor. Never reuse the old
            // page, row, cell or hyperlink ID across a retry.
            unsafe {
                let page = self.cursor_page();
                let id = self.cursor.hyperlink_id;
                if (*page)
                    .set_hyperlink(self.cursor.page_row, self.cursor.page_cell, id)
                    .is_ok()
                {
                    let mem = (*page).memory_mut();
                    (*page).hyperlink_set_mut().use_id(mem, id);
                    return Ok(());
                }

                // Detach the cursor's heap copy so the normal insertion loop
                // can also grow string storage if the repacked page needs it.
                let link = self.cursor.hyperlink.take().ok_or(())?;
                self.cursor.hyperlink_id = 0;
                let node = (*self.cursor.page_pin).node;
                if self
                    .increase_capacity(node, Some(IncreaseCapacity::HyperlinkCells))
                    .is_err()
                {
                    self.cursor.hyperlink = Some(link);
                    self.cursor.hyperlink_id = id;
                    return Err(());
                }
                self.start_hyperlink_with_capacity(&link)?;
            }
        }
    }
}

/// Default codepoints considered whitespace for line-selection trimming. Port of
/// `selection_codepoints.default_line_whitespace`.
pub const DEFAULT_LINE_WHITESPACE: [u32; 3] = [0, ' ' as u32, '\t' as u32];

/// Default boundary codepoints for word selection: `` \t'"│`|:;,()[]{}<>$ ``
/// (plus null). Port of `selection_codepoints.default_word_boundaries`.
pub const DEFAULT_WORD_BOUNDARIES: [u32; 20] = [
    0,
    ' ' as u32,
    '\t' as u32,
    '\'' as u32,
    '"' as u32,
    '│' as u32,
    '`' as u32,
    '|' as u32,
    ':' as u32,
    ';' as u32,
    ',' as u32,
    '(' as u32,
    ')' as u32,
    '[' as u32,
    ']' as u32,
    '{' as u32,
    '}' as u32,
    '<' as u32,
    '>' as u32,
    '$' as u32,
];

/// Options for [`Screen::select_line`]. Port of `Screen.SelectLine`.
#[derive(Debug, Clone, Copy)]
pub struct SelectLine<'a> {
    /// The pin of some part of the line to select.
    pub pin: Pin,
    /// Codepoints to trim from the ends of the selection; `None` disables
    /// trimming. Defaults to [`DEFAULT_LINE_WHITESPACE`].
    pub whitespace: Option<&'a [u32]>,
    /// If true, any semantic-prompt state change is a selection boundary.
    pub semantic_prompt_boundary: bool,
}

impl<'a> SelectLine<'a> {
    /// A `SelectLine` for `pin` with the default whitespace and boundary
    /// settings (matches the Zig struct's field defaults).
    pub fn new(pin: Pin) -> SelectLine<'a> {
        SelectLine {
            pin,
            whitespace: Some(&DEFAULT_LINE_WHITESPACE),
            semantic_prompt_boundary: true,
        }
    }
}

/// Iterator over soft-wrapped lines from a starting pin. Port of
/// `Screen.LineIterator`.
pub struct LineIterator<'a> {
    screen: &'a Screen,
    current: Option<Pin>,
}

impl LineIterator<'_> {
    /// The next soft-wrapped line as a selection, or `None` when exhausted.
    /// Port of `LineIterator.next`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Selection> {
        let current = self.current?;
        let result = self.screen.select_line(SelectLine {
            pin: current,
            whitespace: None,
            semantic_prompt_boundary: false,
        });
        match result {
            None => {
                self.current = None;
                None
            }
            Some(sel) => {
                // SAFETY: end pin valid; node chain live.
                self.current = unsafe { sel.end().down(1) };
                Some(sel)
            }
        }
    }
}

/// Argument to [`Screen::cursor_set_semantic_content`]. Port of the inline
/// union in `cursorSetSemanticContent`.
#[derive(Debug, Clone, Copy)]
pub enum SemanticContentSet {
    Prompt(PromptKind),
    Output,
    Input { clear_eol: bool },
}

// ---- test harness (port of testWriteString / dumpString) ----------------

#[cfg(test)]
impl Screen {
    /// A jank re-implementation of `Terminal.printString`, ported 1:1 from
    /// `Screen.testWriteString`. Writes `text` at the cursor with soft-wrap,
    /// wide-char, and grapheme handling but none of Terminal's features.
    pub fn test_write_string(&mut self, text: &str) {
        use crate::page::{ContentTag, Wide};
        use crate::unicode::codepoint_width;

        for c in text.chars() {
            let c = c as u32;

            // Explicit newline forces a new row.
            if c == '\n' as u32 {
                self.cursor_down_or_scroll();
                self.cursor_horizontal_absolute(0);
                self.cursor.pending_wrap = false;
                if self.cursor.semantic_content_clear_eol {
                    self.cursor_set_semantic_content(SemanticContentSet::Output);
                } else {
                    match self.cursor.semantic_content {
                        SemanticContent::Output => {}
                        SemanticContent::Prompt | SemanticContent::Input => unsafe {
                            (*self.cursor.page_row)
                                .set_semantic_prompt(RowSemanticPrompt::PromptContinuation);
                        },
                    }
                }
                continue;
            }

            let width: usize = if c <= 0xFF {
                1
            } else {
                codepoint_width(c) as usize
            };

            if width == 0 {
                // Zero-width: append as a grapheme to the previous cell.
                // SAFETY: cursor pointers live; width-0 only follows a base char.
                unsafe {
                    let mut cell = self.cursor_cell_left(1);
                    match (*cell).wide() {
                        Wide::Narrow | Wide::Wide => {}
                        Wide::SpacerHead => unreachable!(),
                        Wide::SpacerTail => cell = self.cursor_cell_left(2),
                    }
                    let page = self.cursor_page();
                    let _ = (*page).append_grapheme(self.cursor.page_row, cell, c);
                }
                continue;
            }

            if self.cursor.pending_wrap {
                debug_assert_eq!(self.cursor.x, self.pages.cols() - 1);
                self.cursor.pending_wrap = false;
                // SAFETY: cursor row live.
                unsafe {
                    (*self.cursor.page_row).set_wrap(true);
                }
                self.cursor_down_or_scroll();
                self.cursor_horizontal_absolute(0);
                unsafe {
                    (*self.cursor.page_row).set_wrap_continuation(true);
                }
                match self.cursor.semantic_content {
                    SemanticContent::Output => {}
                    SemanticContent::Input | SemanticContent::Prompt => unsafe {
                        (*self.cursor.page_row)
                            .set_semantic_prompt(RowSemanticPrompt::PromptContinuation);
                    },
                }
            }

            // SAFETY: cursor pointers live throughout the writes below.
            unsafe {
                (*self.cursor.page_row).mark_written();
                match width {
                    1 => {
                        let mut cell = Cell::default();
                        cell.set_content_tag(ContentTag::Codepoint);
                        cell.set_codepoint(c);
                        cell.set_style_id(self.cursor.style_id);
                        cell.set_protected(self.cursor.protected);
                        cell.set_semantic_content(self.cursor.semantic_content);
                        *self.cursor.page_cell = cell;

                        if self.cursor.style_id != style::DEFAULT_ID {
                            let page = self.cursor_page();
                            let mem = (*page).memory_mut();
                            (*page).styles().use_id(mem, self.cursor.style_id);
                            (*self.cursor.page_row).set_styled(true);
                        }
                        if self.cursor.hyperlink_id > 0 {
                            let _ = self.cursor_set_hyperlink();
                        }
                    }
                    2 => {
                        // Wide char: emit a spacer head first if at the last col.
                        if self.cursor.x == self.pages.cols() - 1 {
                            let mut head = Cell::default();
                            head.set_content_tag(ContentTag::Codepoint);
                            head.set_codepoint(0);
                            head.set_wide(Wide::SpacerHead);
                            head.set_protected(self.cursor.protected);
                            head.set_semantic_content(self.cursor.semantic_content);
                            *self.cursor.page_cell = head;
                            if self.cursor.hyperlink_id > 0 {
                                let _ = self.cursor_set_hyperlink();
                            }
                            (*self.cursor.page_row).set_wrap(true);
                            self.cursor_down_or_scroll();
                            self.cursor_horizontal_absolute(0);
                            (*self.cursor.page_row).set_wrap_continuation(true);
                        }

                        (*self.cursor.page_row).mark_written();
                        let mut wide = Cell::default();
                        wide.set_content_tag(ContentTag::Codepoint);
                        wide.set_codepoint(c);
                        wide.set_style_id(self.cursor.style_id);
                        wide.set_wide(Wide::Wide);
                        wide.set_protected(self.cursor.protected);
                        wide.set_semantic_content(self.cursor.semantic_content);
                        *self.cursor.page_cell = wide;
                        if self.cursor.hyperlink_id > 0 {
                            let _ = self.cursor_set_hyperlink();
                        }

                        self.cursor_right(1);
                        let mut tail = Cell::default();
                        tail.set_content_tag(ContentTag::Codepoint);
                        tail.set_codepoint(0);
                        tail.set_wide(Wide::SpacerTail);
                        tail.set_protected(self.cursor.protected);
                        tail.set_semantic_content(self.cursor.semantic_content);
                        *self.cursor.page_cell = tail;
                        if self.cursor.hyperlink_id > 0 {
                            let _ = self.cursor_set_hyperlink();
                        }

                        if self.cursor.style_id != style::DEFAULT_ID {
                            let page = self.cursor_page();
                            let mem = (*page).memory_mut();
                            (*page).styles().use_id(mem, self.cursor.style_id);
                            (*page).styles().use_id(mem, self.cursor.style_id);
                            (*self.cursor.page_row).set_styled(true);
                        }
                    }
                    _ => unreachable!(),
                }
            }

            if self.cursor.x + 1 < self.pages.cols() {
                self.cursor_right(1);
            } else {
                self.cursor.pending_wrap = true;
            }
        }
    }
}

impl Screen {
    /// Dump the region `[tl, br]` (inclusive) as plain text, one row per line.
    /// A restricted port of `dumpString` (`.plain` emit, `trim: false`):
    /// concatenates each row's cell codepoints, optionally unwrapping
    /// soft-wrap. Used by both the test harness and `Terminal::plain_string`.
    ///
    /// Blank (untexted) cells are accumulated in a running counter and only
    /// flushed as spaces once a non-blank cell is found — this mirrors
    /// `formatter.zig`'s `blank_cells` accumulator (formatter.zig ~line
    /// 1090-1184), which resets only at a hard row boundary (`!row.wrap ||
    /// !unwrap`), NOT at a soft-wrap join. This matters: it means trailing
    /// blank cells at the end of a wrapped row are carried across the join
    /// and re-emitted once a later non-blank cell appears in the merged run,
    /// rather than being silently trimmed away at the row boundary.
    ///
    /// ENGINE BUG FIX (M1 backfill): a previous version of this function
    /// trimmed each row's trailing blanks independently before
    /// concatenating, which silently dropped exactly the blank cells this
    /// accumulator is meant to preserve across soft-wrap joins. Caught by
    /// porting "Terminal: eraseChars wide char wrap boundary conditions" and
    /// the "Terminal: deleteLines wide character spacer head *" scroll-margin
    /// family (Terminal.zig), whose expected `plainStringUnwrapped` output
    /// literals only matched once this was fixed.
    pub fn dump_string(&self, tag: Tag, unwrap: bool) -> String {
        use crate::page::Wide;
        let mut out = String::new();
        let mut first = true;
        let mut blank_cells = 0usize;
        let mut it = self.pages.row_iterator(
            Direction::RightDown,
            Point::new(tag, Default::default()),
            None,
        );
        // SAFETY: iterator yields valid pins into live pages.
        unsafe {
            while let Some(pin) = it.next() {
                let (row, _) = pin.row_and_cell();
                let wrap_cont = (*row).wrap_continuation();
                let hard_boundary = !(unwrap && wrap_cont);
                if !first && hard_boundary {
                    out.push('\n');
                    // A hard row boundary drops any accumulated trailing
                    // blanks from the previous row (they'd just be
                    // whitespace right before a newline).
                    blank_cells = 0;
                }
                first = false;

                // Also reset if this row doesn't continue a wrap (mirrors
                // the same condition in formatter.zig).
                if hard_boundary {
                    blank_cells = 0;
                }

                let page = self.pages.node_data(pin.node);
                let cols = page.size.cols as usize;
                let cells = page.get_cells(row);
                let base = cells.cast::<Cell>();

                for x in 0..cols {
                    let cell = *base.add(x);
                    match cell.wide() {
                        Wide::SpacerTail | Wide::SpacerHead => continue,
                        _ => {}
                    }
                    let cp = cell.codepoint();
                    if cp == 0 {
                        blank_cells += 1;
                        continue;
                    }
                    if blank_cells > 0 {
                        for _ in 0..blank_cells {
                            out.push(' ');
                        }
                        blank_cells = 0;
                    }
                    if let Some(ch) = char::from_u32(cp) {
                        out.push(ch);
                        // Append graphemes if present.
                        let has_grapheme =
                            cell.content_tag() == crate::page::ContentTag::CodepointGrapheme;
                        if let Some(slice) = has_grapheme
                            .then(|| page.lookup_grapheme(base.add(x)))
                            .flatten()
                        {
                            for gc in (*slice).iter().filter_map(|&g| char::from_u32(g)) {
                                out.push(gc);
                            }
                        }
                    }
                }
            }
        }
        // Trailing accumulated blanks at the very end of output are dropped
        // (matches the plain formatter, which does not emit trailing
        // whitespace/empty rows).
        while out.ends_with('\n') {
            out.pop();
        }
        out
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Untrack any kitty graphics placement pins before the PageList tears
        // down (mirrors Zig `ImageStorage.deinit` running in `Screen.deinit`).
        self.kitty_images.deinit(&mut self.pages);
        // The cursor pin is untracked as part of PageList teardown; the heap
        // hyperlink (if any) frees with the cursor. Nothing else to do — Box and
        // Vec drops handle the owned state.
    }
}

/// The codepoint at `pin` for finding a word. Either half of a wide character,
/// and the spacer that ends a row when one wraps, stand for that character. Port
/// of `selectWordCodepoint`.
///
/// # Safety
/// `pin` must be live.
unsafe fn select_word_codepoint(pin: Pin) -> Option<u32> {
    use crate::page::Wide;
    // SAFETY: the pin is live, and so are its neighbors.
    let cell = unsafe {
        let cell = *pin.row_and_cell().1;
        match cell.wide() {
            Wide::Narrow | Wide::Wide => cell,
            Wide::SpacerTail => *pin.left(1).row_and_cell().1,
            Wide::SpacerHead => {
                let next = pin.down(1)?;
                let owner = *next.left(next.x as usize).row_and_cell().1;
                if owner.wide() != Wide::Wide {
                    return None;
                }
                owner
            }
        }
    };
    cell.has_text().then(|| cell.codepoint())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_1_1;
