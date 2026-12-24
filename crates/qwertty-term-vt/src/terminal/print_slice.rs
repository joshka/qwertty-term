//! Printing runs of codepoints in batches. Port of `Terminal.printSlice` and
//! its helpers (`Terminal.zig:597-1895`).
//!
//! Every path here produces exactly what [`Terminal::print`] would produce one
//! codepoint at a time. Anything it can't reason about goes back to `print`.

use crate::charsets::{self, Charset};
use crate::kitty::unicode::PLACEHOLDER;
use crate::modes::Mode;
use crate::page::ref_set::SetId;
use crate::page::size::{CellCountInt, StyleCountInt};
use crate::page::style::DEFAULT_ID;
use crate::page::{Cell, ContentTag, Page, Wide};
use crate::screen::Screen;
use crate::screen::cursor::Cursor;
use crate::unicode::{BreakState, Properties, grapheme_break_class, properties};

use super::Terminal;

/// The input of a batch: `u32` for any codepoints, `u8` for printable ASCII,
/// which needs no classification.
pub(super) trait Codepoint: Copy {
    const ASCII: bool;
    fn get(self) -> u32;
}

impl Codepoint for u32 {
    const ASCII: bool = false;
    #[inline(always)]
    fn get(self) -> u32 {
        self
    }
}

impl Codepoint for u8 {
    const ASCII: bool = true;
    #[inline(always)]
    fn get(self) -> u32 {
        u32::from(self)
    }
}

/// The properties `print` uses for a codepoint: codepoints up to 0xFF always
/// have width 1, because `print` doesn't look them up.
#[inline(always)]
fn print_properties(cp: u32) -> Properties {
    let mut p = properties(cp);
    if cp <= 0xFF {
        p.width = 1;
    }
    p
}

/// Whether there is a grapheme break between two adjacent codepoints with no
/// earlier context.
#[inline(always)]
fn breaks(prev: Properties, next: Properties) -> bool {
    let mut state = BreakState::Default;
    grapheme_break_class(prev.grapheme_break, next.grapheme_break, &mut state)
}

#[inline(always)]
fn with_wide(bits: u64, wide: Wide) -> u64 {
    let mut cell = Cell::from_cval(bits);
    cell.set_wide(wide);
    cell.cval()
}

/// `bits` with a codepoint, cut to 21 bits as [`Cell::set_codepoint`] does so
/// that an invalid one can't change the other fields.
#[inline(always)]
fn with_codepoint(bits: u64, cp: u32) -> Cell {
    Cell::from_cval(bits | (u64::from(cp & 0x1F_FFFF) << Cell::CONTENT_BIT_OFFSET))
}

impl Terminal {
    /// Print a run of codepoints at once. Semantically identical to calling
    /// [`print`](Self::print) for each codepoint in order, but much faster
    /// because it batches cell writes and hoists per-codepoint checks out of
    /// the hot loop. Port of `printSlice`.
    ///
    /// The codepoints must all be printable (no C0 controls). The VT stream
    /// only ever hands printable ground-state codepoints here.
    pub fn print_slice(&mut self, cps: &[u32]) {
        self.print_slice_of(cps);
    }

    /// [`print_slice`](Self::print_slice) for text that is all printable ASCII
    /// (0x20 to 0x7F), given as bytes, so it is never widened or classified.
    /// Port of `printSliceAscii`.
    pub fn print_slice_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.iter().all(|b| (0x20..=0x7F).contains(b)));
        self.print_slice_of(bytes);
    }

    /// Port of `printSliceOf`.
    fn print_slice_of<C: Codepoint>(&mut self, cps: &[C]) {
        // Wraparound must be on so the row fill can assume soft wraps. Insert
        // mode shifts cells per print, and a single shift maps one codepoint.
        let fast = self.status_display == super::StatusDisplay::Main
            && !self.modes.get(Mode::Insert)
            && self.modes.get(Mode::Wraparound)
            && self.screen().charset.single_shift.is_none();
        if !fast {
            for &cp in cps {
                self.print(cp.get());
            }
            return;
        }

        // Specialized on whether a hyperlink is open so that unlinked text
        // doesn't pay for the linking. A slice never spans an OSC 8.
        if self.screen().cursor.hyperlink_id != 0 {
            self.print_slice_linked(cps);
        } else {
            self.print_slice_batched::<false, C>(cps);
        }
    }

    #[inline(never)]
    fn print_slice_linked<C: Codepoint>(&mut self, cps: &[C]) {
        self.print_slice_batched::<true, C>(cps);
    }

    /// Port of `printSliceBatched`.
    #[inline(always)]
    fn print_slice_batched<const LINKED: bool, C: Codepoint>(&mut self, cps: &[C]) {
        let clusters = self.modes.get(Mode::GraphemeCluster);

        // With clustering and a left margin, print() consults the cell left of
        // the margin after wrapping, so only [0x10, 0xFF] can be batched. The
        // same goes for a mapped charset, where print() handles width and
        // clustering before mapping.
        let charset = &self.screen().charset;
        let allow_unicode = match charset.charsets.get(charset.gl) {
            Charset::Utf8 | Charset::Ascii => !clusters || self.scrolling_region.left == 0,
            _ => false,
        };

        let mut i = 0;
        while i < cps.len() {
            let consumed = self.print_slice_fast::<LINKED, C>(&cps[i..], clusters, allow_unicode);
            if consumed == 0 {
                self.print(cps[i].get());
                i += 1;
                continue;
            }
            i += consumed;

            // If the batch ended at a width transition, continue with the
            // mixed-width fill: in text that alternates width classes every
            // few codepoints (CJK with spaces, digits and punctuation) setting
            // up a batch per run would dominate. ASCII is all one width.
            if !C::ASCII && i < cps.len() {
                let prev = cps[i - 1].get();
                if let Some(prev) = slice_transition(prev, cps[i].get(), clusters, allow_unicode) {
                    i += self.print_slice_mixed::<LINKED, C>(&cps[i..], prev, clusters);
                }
            }
        }
    }

    /// Print a prefix of `cps` with a batched fill and return the number of
    /// codepoints consumed. Zero means the caller must `print` the first one.
    /// Port of `printSliceFast`.
    #[inline(always)]
    pub(super) fn print_slice_fast<const LINKED: bool, C: Codepoint>(
        &mut self,
        cps: &[C],
        clusters: bool,
        allow_unicode: bool,
    ) -> usize {
        if C::ASCII {
            return self.print_slice_fill::<false, LINKED, C>(cps, clusters, allow_unicode);
        }

        let cp0 = cps[0].get();
        if cp0 <= 0xFF {
            // The stream routes C0 controls to execute, but this is public API.
            if cp0 < 0x10 {
                return 0;
            }
            return self.print_slice_fill::<false, LINKED, C>(cps, clusters, allow_unicode);
        }

        // The Kitty graphics placeholder requires row bookkeeping.
        if !allow_unicode || cp0 == PLACEHOLDER {
            return 0;
        }

        // With clustering, print() may attach the first codepoint to the
        // previous cell. Take it only if it starts a new cluster. A pending
        // wrap is left to print(), which may attach instead of wrapping.
        let props = properties(cp0);
        if clusters {
            let cursor = &self.screen().cursor;
            if cursor.pending_wrap {
                return 0;
            }
            if cursor.x != 0 {
                // SAFETY: the cursor row is live and x > 0. A spacer tail is
                // never in column 0, so the second step left is in bounds.
                let prev = unsafe {
                    let immediate = *self.screen().cursor_cell_left(1);
                    if immediate.wide() == Wide::SpacerTail {
                        *self.screen().cursor_cell_left(2)
                    } else {
                        immediate
                    }
                };
                if prev.codepoint() != 0 {
                    // Grapheme data needs the whole cluster replayed.
                    if prev.has_grapheme() || !breaks(properties(prev.codepoint()), props) {
                        return 0;
                    }
                }
            }
        }

        match props.width {
            1 => self.print_slice_fill::<false, LINKED, C>(cps, clusters, allow_unicode),
            2 => self.print_slice_fill::<true, LINKED, C>(cps, clusters, allow_unicode),
            _ => 0,
        }
    }

    /// The bits of a narrow cell with no codepoint in the cursor's style.
    #[inline(always)]
    fn slice_template(cursor: &Cursor, linked: bool) -> u64 {
        let mut t = Cell::default();
        t.set_content_tag(ContentTag::Codepoint);
        t.set_style_id(cursor.style_id);
        t.set_wide(Wide::Narrow);
        t.set_protected(cursor.protected);
        t.set_hyperlink(linked);
        t.set_semantic_content(cursor.semantic_content);
        t.cval()
    }

    /// The column after the last one that text from the cursor can use.
    #[inline(always)]
    fn slice_right_limit(&self, x: CellCountInt) -> CellCountInt {
        if x > self.scrolling_region.right {
            self.cols
        } else {
            self.scrolling_region.right + 1
        }
    }

    /// Record that the first `k` cells from the cursor were written, and move
    /// the cursor past them, onto the last one with a pending wrap if they
    /// reach the right limit.
    ///
    /// # Safety
    ///
    /// The `k > 0` cells from the cursor must be in the cursor's row. With
    /// `LINKED` they must be flagged as linked without a map entry, and the
    /// page's hyperlink map must have room for them.
    #[inline(always)]
    unsafe fn slice_finish_row<const LINKED: bool>(&mut self, k: usize, avail: usize, last: u32) {
        debug_assert!(k > 0 && k <= avail);
        self.previous_char = Some(last);
        let screen = self.screen_mut();
        // SAFETY: the cursor's row, cells and page are live. See above.
        unsafe {
            Self::slice_mark_written::<LINKED>(screen, k);
        }
        if k == avail {
            screen.cursor_right((k - 1) as CellCountInt);
            screen.cursor.pending_wrap = true;
        } else {
            screen.cursor_right(k as CellCountInt);
        }
    }

    /// Set the row flags for the first `k` cells from the cursor and link them.
    ///
    /// # Safety
    ///
    /// As for [`slice_finish_row`](Self::slice_finish_row).
    #[inline(always)]
    unsafe fn slice_mark_written<const LINKED: bool>(screen: &Screen, k: usize) {
        let cursor = &screen.cursor;
        let (row, cells, link) = (cursor.page_row, cursor.page_cell, cursor.hyperlink_id);
        let styled = cursor.style_id != DEFAULT_ID;
        // SAFETY: guaranteed by the caller.
        unsafe {
            (*row).mark_written();
            if styled {
                (*row).set_styled(true);
            }
            if LINKED {
                let page: *mut Page = screen.cursor_page();
                let cells = std::slice::from_raw_parts(cells, k);
                (*page).set_hyperlink_run(row, cells, link);
            }
        }
    }

    /// Write the cell a wide codepoint can't use at the right edge (a spacer
    /// head, or a blank cell inside a right margin), and wrap.
    ///
    /// # Safety
    ///
    /// The cursor must be on the last cell before `right_limit`. That cell must
    /// have no hyperlink or grapheme data, and its style reference must already
    /// be the cursor's. With `LINKED` the hyperlink map must have room for it.
    unsafe fn slice_wide_at_edge<const LINKED: bool>(
        &mut self,
        template: u64,
        right_limit: CellCountInt,
    ) {
        let cursor = &self.screen().cursor;
        let (row, cell) = (cursor.page_row, cursor.page_cell);
        // SAFETY: the cursor's row and cell are live, and see above.
        unsafe {
            let mut bits = template;
            if right_limit == self.cols {
                (*row).set_wrap(true);
                bits = with_wide(bits, Wide::SpacerHead);
            }
            *cell = Cell::from_cval(bits);
            Self::slice_mark_written::<LINKED>(self.screen(), 1);
        }
        self.print_wrap();
    }

    /// Fill rows with codepoints of one width class. The caller validated the
    /// first codepoint. Port of `printSliceFill`.
    #[inline(always)]
    fn print_slice_fill<const WIDE: bool, const LINKED: bool, C: Codepoint>(
        &mut self,
        cps: &[C],
        clusters: bool,
        allow_unicode: bool,
    ) -> usize {
        let cells_per_cp: usize = if WIDE { 2 } else { 1 };
        let table = {
            let charset = &self.screen().charset;
            match charset.charsets.get(charset.gl) {
                Charset::Utf8 | Charset::Ascii => None,
                set => Some(charsets::table(set)),
            }
        };
        debug_assert!(table.is_none() || !allow_unicode);

        let run_len = if C::ASCII {
            cps.len()
        } else {
            slice_run_len::<WIDE, C>(cps, clusters, allow_unicode)
        };
        debug_assert!(run_len > 0);

        let mut printed = 0;
        while printed < run_len {
            // Wrap first so that the cursor is where the next codepoint goes.
            if self.screen().cursor.pending_wrap {
                self.print_wrap();
            }
            let screen = self.screen();
            let cursor = &screen.cursor;
            let right_limit = self.slice_right_limit(cursor.x);

            // print() has special handling for a wide character in a region
            // that is one column wide.
            if WIDE && right_limit - self.scrolling_region.left <= 1 {
                break;
            }

            // Style and hyperlink IDs are per page and a wrap can move the
            // cursor to another page, so read them for every row. If the link
            // couldn't be moved there is none any more.
            let (style_id, cells, row) = (cursor.style_id, cursor.page_cell, cursor.page_row);
            if LINKED && cursor.hyperlink_id == 0 {
                break;
            }
            debug_assert_eq!(LINKED, cursor.hyperlink_id != 0);
            let avail = usize::from(right_limit - cursor.x);
            debug_assert!(avail > 0);
            let template = Self::slice_template(cursor, LINKED);
            let expected = Cell::simple_check_expected(style_id);

            // SAFETY: the cursor's page is live, and nothing below moves or
            // replaces it before the next iteration reads it again.
            let page: *mut Page = unsafe { screen.cursor_page() };
            let links_free = if LINKED {
                // SAFETY: as above.
                unsafe { (*page).hyperlink_cells_free() }
            } else {
                usize::MAX
            };

            if WIDE && avail == 1 {
                // SAFETY: `cells` is the cursor's cell.
                if unsafe { (*cells).cval() } & Cell::SIMPLE_MASK != expected || links_free == 0 {
                    break;
                }
                // SAFETY: the cell is plain, in our style, and there is room
                // for a link.
                unsafe { self.slice_wide_at_edge::<LINKED>(template, right_limit) };
                continue;
            }

            // Write only what fits in the hyperlink map. When nothing fits,
            // print() grows the page. Growing it here would replace the page
            // under the pointers we hold.
            let count = (avail / cells_per_cp)
                .min(run_len - printed)
                .min(links_free / cells_per_cp);
            if LINKED && count == 0 {
                break;
            }
            debug_assert!(count > 0);
            let cell_count = count * cells_per_cp;
            let row_cps = &cps[printed..printed + count];

            // Cells written, always whole codepoints.
            let mut k = 0;
            // SAFETY: `cell_count <= avail`, so all cells are in the cursor's
            // row and `page` owns them. Every cell in a plain style holds one
            // reference to it, so the counts moved below are exact.
            unsafe {
                while k < cell_count {
                    let mut simple = if k == 0 && (*row).blank() {
                        // Every cell is zero, and simple once it has a
                        // reference to our style.
                        if style_id != DEFAULT_ID {
                            let mem = (*page).memory_mut();
                            let n = SetId::from_usize(cell_count);
                            (*page).styles().use_multiple(mem, style_id, n);
                        }
                        cell_count
                    } else {
                        k + matching_cells(cells.add(k), cell_count - k, expected)
                    };
                    simple -= (simple - k) % cells_per_cp;
                    store_run::<WIDE, C>(
                        cells.add(k),
                        &row_cps[k / cells_per_cp..simple / cells_per_cp],
                        template,
                        table,
                    );
                    k = simple;
                    if k >= cell_count {
                        break;
                    }

                    // A run of cells that differ only by their style, as when
                    // a program redraws styled rows.
                    if !WIDE {
                        let old_style = (*cells.add(k)).style_id();
                        let old = Cell::simple_check_expected(old_style);
                        if (*cells.add(k)).cval() & Cell::SIMPLE_MASK == old {
                            debug_assert_ne!(old_style, style_id);
                            let n = matching_cells(cells.add(k), cell_count - k, old);
                            move_style_refs(page, old_style, style_id, n);
                            store_run::<WIDE, C>(cells.add(k), &row_cps[k..k + n], template, table);
                            k += n;
                            continue;
                        }
                    }

                    // Anything else that needs cleanup goes to print().
                    let old = std::slice::from_raw_parts_mut(cells.add(k), cells_per_cp);
                    if old
                        .iter()
                        .any(|c| c.wide() != Wide::Narrow || c.has_grapheme() || c.hyperlink())
                    {
                        break;
                    }
                    for cell in old {
                        move_style_refs(page, cell.style_id(), style_id, 1);
                    }
                    let at = k / cells_per_cp;
                    store_run::<WIDE, C>(cells.add(k), &row_cps[at..=at], template, table);
                    k += cells_per_cp;
                }

                if k > 0 {
                    printed += k / cells_per_cp;
                    self.slice_finish_row::<LINKED>(k, avail, cps[printed - 1].get());
                }
            }

            // The cursor is on a cell that needs print().
            if k < cell_count {
                break;
            }
        }

        self.screen().assert_integrity();
        printed
    }

    /// Fill rows with codepoints of both width classes and return the number
    /// consumed. `prev` is the codepoint printed right before the slice, and
    /// the first codepoint must be eligible after it (see [`slice_transition`]).
    /// Stops at the first codepoint or cell that needs `print`, and after a
    /// long stretch of one width class, which
    /// [`print_slice_fill`](Self::print_slice_fill) handles better. Port of
    /// `printSliceMixed`.
    #[inline(never)]
    fn print_slice_mixed<const LINKED: bool, C: Codepoint>(
        &mut self,
        cps: &[C],
        prev: Properties,
        clusters: bool,
    ) -> usize {
        let mut state = MixedRow {
            cps,
            template: 0,
            expected: 0,
            cells: std::ptr::null_mut(),
            avail: 0,
            p: 0,
            k: 0,
            same: 0,
            n_default: 0,
            prev,
        };

        while state.p < cps.len() {
            // Each row stops only after classifying the codepoint it stops at,
            // so an eligible codepoint follows a pending wrap here.
            if self.screen().cursor.pending_wrap {
                self.print_wrap();
            }
            let right_limit = self.slice_right_limit(self.screen().cursor.x);
            if right_limit - self.scrolling_region.left <= 1 {
                break;
            }

            let cursor = &self.screen().cursor;
            let style_id = cursor.style_id;
            if LINKED && cursor.hyperlink_id == 0 {
                break;
            }
            debug_assert_eq!(LINKED, cursor.hyperlink_id != 0);
            state.cells = cursor.page_cell;
            state.avail = usize::from(right_limit - cursor.x);
            state.k = 0;
            state.template = Self::slice_template(cursor, LINKED);
            state.expected = Cell::simple_check_expected(style_id);
            let simple = Cell::from_cval(Self::slice_template(cursor, false));
            let styled = style_id != DEFAULT_ID;

            // SAFETY: the cursor's page is live, and nothing moves or replaces
            // it until the wrap at the end of this row. `state.cells` and
            // `state.avail` describe the rest of the cursor's row, and
            // `state.fill` keeps `k` within it. A row that might not fit in the
            // hyperlink map is left to `print_slice_fill`.
            unsafe {
                let page: *mut Page = self.screen().cursor_page();
                if LINKED && (*page).hyperlink_cells_free() < state.avail {
                    break;
                }

                let mut stop = state.fill(clusters, styled);
                while stop == Stop::Restyle {
                    // The next cells differ by their style only, or need
                    // print(). Done here so that `fill` makes no calls.
                    let width = usize::from(print_properties(cps[state.p].get()).width);
                    let cells = std::slice::from_raw_parts_mut(state.cells.add(state.k), width);
                    if !restyle(page, cells, style_id) {
                        stop = Stop::Done;
                        break;
                    }
                    cells.fill(simple);
                    stop = state.fill(clusters, styled);
                }

                // The cells in the default style that were overwritten (or are
                // about to be, at the edge) each need a style reference.
                if styled && state.n_default > 0 {
                    let mem = (*page).memory_mut();
                    let n = SetId::from_usize(state.n_default);
                    (*page).styles().use_multiple(mem, style_id, n);
                }
                state.n_default = 0;

                if state.k > 0 {
                    let last = cps[state.p - 1].get();
                    self.slice_finish_row::<LINKED>(state.k, state.avail, last);
                }

                match stop {
                    Stop::RowFull => {}
                    // `fill` checked that the last cell is plain.
                    Stop::WideAtEdge => {
                        self.slice_wide_at_edge::<LINKED>(state.template, right_limit);
                    }
                    Stop::Restyle | Stop::Done => break,
                }
            }
        }

        self.screen().assert_integrity();
        state.p
    }
}

/// The length of the prefix of `cps` that is eligible for one batch of the
/// width class of the first codepoint. Each codepoint after the first follows a
/// fresh single-codepoint cell, so the grapheme break check is exact.
#[inline(always)]
fn slice_run_len<const WIDE: bool, C: Codepoint>(
    cps: &[C],
    clusters: bool,
    allow_unicode: bool,
) -> usize {
    let width = if WIDE { 2 } else { 1 };
    let mut idx = 1;
    while idx < cps.len() {
        let cp = cps[idx].get();
        // [0x10, 0xFF] is always narrow and never clusters.
        if !WIDE && (0x10..=0xFF).contains(&cp) {
            idx += 1;
            idx += latin1_prefix(&cps[idx..]);
            continue;
        }
        if cp <= 0xFF || !allow_unicode || cp == PLACEHOLDER {
            break;
        }
        let props = properties(cp);
        if props.width != width {
            break;
        }
        if clusters && !breaks(properties(cps[idx - 1].get()), props) {
            break;
        }
        idx += 1;
        // Ideographs never cluster with each other either.
        if WIDE && IDEOGRAPHS.contains(&cp) {
            idx += ideograph_prefix(&cps[idx..]);
        }
    }
    idx
}

/// CJK ideographs, which are all wide and break from each other.
const IDEOGRAPHS: std::ops::RangeInclusive<u32> = 0x4E00..=0x9FFF;

/// The number of leading [`IDEOGRAPHS`], a multiple of the block size so that
/// the check vectorizes.
#[inline(always)]
fn ideograph_prefix<C: Codepoint>(cps: &[C]) -> usize {
    let mut n = 0;
    for block in cps.chunks_exact(8) {
        if !block
            .iter()
            .fold(true, |all, c| all & IDEOGRAPHS.contains(&c.get()))
        {
            break;
        }
        n += block.len();
    }
    n
}

/// The number of leading codepoints in `[0x10, 0xFF]`, checked in blocks so
/// that the check vectorizes.
#[inline(always)]
fn latin1_prefix<C: Codepoint>(cps: &[C]) -> usize {
    let in_range = |c: &C| c.get().wrapping_sub(0x10) <= 0xEF;
    let mut n = 0;
    for block in cps.chunks_exact(8) {
        if !block.iter().fold(true, |all, c| all & in_range(c)) {
            break;
        }
        n += block.len();
    }
    n + cps[n..].iter().take_while(|c| in_range(c)).count()
}

/// The number of leading cells whose bits under [`Cell::SIMPLE_MASK`] equal
/// `target`, checked in blocks so that the check vectorizes.
///
/// # Safety
///
/// `cells` must be valid for reads of `len` cells.
#[inline(always)]
unsafe fn matching_cells(cells: *const Cell, len: usize, target: u64) -> usize {
    // SAFETY: guaranteed by the caller.
    let cells = unsafe { std::slice::from_raw_parts(cells, len) };
    let differs = |c: &Cell| (c.cval() & Cell::SIMPLE_MASK) ^ target;
    let mut n = 0;
    for block in cells.chunks_exact(4) {
        if block.iter().fold(0, |any, c| any | differs(c)) != 0 {
            break;
        }
        n += block.len();
    }
    n + cells[n..].iter().take_while(|c| differs(c) == 0).count()
}

/// Write `cps` as fresh cells. Port of `printSliceStoreRun` and the pair loop
/// of `printSliceFill`.
///
/// # Safety
///
/// `cells` must be valid for writes of one cell for each codepoint, or two with
/// `WIDE`, and whatever the old cells referenced must be accounted for.
#[inline(always)]
unsafe fn store_run<const WIDE: bool, C: Codepoint>(
    cells: *mut Cell,
    cps: &[C],
    template: u64,
    table: Option<&[u16; charsets::TABLE_LEN]>,
) {
    let per_cp = if WIDE { 2 } else { 1 };
    // SAFETY: guaranteed by the caller.
    let cells = unsafe { std::slice::from_raw_parts_mut(cells, cps.len() * per_cp) };
    if WIDE {
        let wide = with_wide(template, Wide::Wide);
        let tail = Cell::from_cval(with_wide(template, Wide::SpacerTail));
        for (pair, cp) in cells.chunks_exact_mut(2).zip(cps) {
            pair[0] = with_codepoint(wide, cp.get());
            pair[1] = tail;
        }
    } else if let Some(table) = table {
        for (cell, cp) in cells.iter_mut().zip(cps) {
            *cell = with_codepoint(template, u32::from(table[cp.get() as usize]));
        }
    } else {
        for (cell, cp) in cells.iter_mut().zip(cps) {
            *cell = with_codepoint(template, cp.get());
        }
    }
}

/// Move `n` cell references from the style `old` to the style `new`.
///
/// # Safety
///
/// `page` must be live, with at least `n` references to `old`, and `new` must
/// have a live reference.
#[inline(always)]
unsafe fn move_style_refs(page: *mut Page, old: StyleCountInt, new: StyleCountInt, n: usize) {
    if old == new {
        return;
    }
    // SAFETY: guaranteed by the caller.
    unsafe {
        let mem = (*page).memory_mut();
        if old != DEFAULT_ID {
            (*page)
                .styles()
                .release_multiple(mem, old, SetId::from_usize(n));
        }
        if new != DEFAULT_ID {
            (*page)
                .styles()
                .use_multiple(mem, new, SetId::from_usize(n));
        }
    }
}

/// Move the style references of `cells` to `style_id` if they are all simple
/// cells apart from their style. Otherwise change nothing and return false.
/// Port of `printSliceRestyle`.
///
/// # Safety
///
/// `page` must be live and own `cells`, and `style_id` must have a live
/// reference.
unsafe fn restyle(page: *mut Page, cells: &[Cell], style_id: StyleCountInt) -> bool {
    let plain =
        |c: &Cell| c.cval() & Cell::SIMPLE_MASK == Cell::simple_check_expected(c.style_id());
    if !cells.iter().all(plain) {
        return false;
    }
    for cell in cells {
        // SAFETY: a plain cell holds one reference to its style.
        unsafe { move_style_refs(page, cell.style_id(), style_id, 1) };
    }
    true
}

/// Whether `cp`, right after `prev` which a batch just printed, can start a
/// mixed-width batch: it is of the other width class and `print` would give it
/// a new cell. Returns the properties of `prev` if so.
///
/// A batch only stops before a codepoint of the other width class at the end of
/// its run, so `prev` is in a fresh single-codepoint cell and the check is
/// exact. Port of `printSliceTransition`.
#[inline(always)]
fn slice_transition(prev: u32, cp: u32, clusters: bool, allow_unicode: bool) -> Option<Properties> {
    if !allow_unicode || cp < 0x10 || cp == PLACEHOLDER {
        return None;
    }
    let prev = print_properties(prev);
    let next = print_properties(cp);
    if next.width == 0 || next.width == prev.width {
        return None;
    }
    if clusters && cp > 0xFF && !breaks(prev, next) {
        return None;
    }
    Some(prev)
}

/// Why [`MixedRow::fill`] stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The next codepoint is eligible but the row is full.
    RowFull,
    /// The next codepoint is wide and one plain cell is left in the row.
    WideAtEdge,
    /// The next codepoint's cells aren't simple cells in our style or the
    /// default one.
    Restyle,
    /// The end of the slice, a codepoint or cell that needs `print`, or a long
    /// stretch of one width class.
    Done,
}

/// The state of [`Terminal::print_slice_mixed`]. Port of `PrintSliceMixedRow`.
struct MixedRow<'a, C> {
    cps: &'a [C],
    /// The cell to write without its codepoint, and the masked bits of a simple
    /// cell in our style.
    template: u64,
    expected: u64,
    /// The cells from the cursor to the right limit, how many there are, and
    /// how many were written.
    cells: *mut Cell,
    avail: usize,
    k: usize,
    /// Codepoints consumed.
    p: usize,
    /// Codepoints of one width class written in a row.
    same: usize,
    /// Cells in the default style that were overwritten and still need a
    /// reference to our style.
    n_default: usize,
    /// The last codepoint written, always as a fresh cell.
    prev: Properties,
}

impl<C: Codepoint> MixedRow<'_, C> {
    /// Hand back to `print_slice_fill` after this many codepoints of one width.
    const HOMOGENEOUS_MAX: usize = 32;

    /// Fill the row, specialized on whether the break check runs and whether
    /// cells need style references.
    ///
    /// # Safety
    ///
    /// `cells` must be valid for reads and writes of `avail` cells, and the
    /// caller must account for `n_default` and link the cells it wrote.
    unsafe fn fill(&mut self, clusters: bool, styled: bool) -> Stop {
        // SAFETY: guaranteed by the caller.
        unsafe {
            match (clusters, styled) {
                (true, true) => self.fill_row::<true, true>(),
                (true, false) => self.fill_row::<true, false>(),
                (false, true) => self.fill_row::<false, true>(),
                (false, false) => self.fill_row::<false, false>(),
            }
        }
    }

    /// The loop makes no calls, and apart from the exits it branches only on
    /// the row end and the cell checks, which are predictable. The width class
    /// only selects values.
    ///
    /// # Safety
    ///
    /// As for [`fill`](Self::fill).
    #[inline(never)]
    unsafe fn fill_row<const CLUSTERS: bool, const STYLED: bool>(&mut self) -> Stop {
        let (cps, cells, avail) = (self.cps, self.cells, self.avail);
        let (template, expected) = (self.template, self.expected);
        debug_assert!(STYLED || expected == 0);
        let tail = Cell::from_cval(with_wide(template, Wide::SpacerTail));
        let wide = [template, with_wide(template, Wide::Wide)];
        let (mut p, mut k, mut same) = (self.p, self.k, self.same);
        let (mut prev, mut n_default) = (self.prev, self.n_default);

        let stop = loop {
            let Some(cp) = cps.get(p) else {
                break Stop::Done;
            };
            let cp = cp.get();
            let cur = print_properties(cp);
            let width = usize::from(cur.width);

            // Classify the codepoint before looking at the row: a grapheme
            // continuation attaches to the pending cell instead of wrapping.
            let mut eligible = (cp >= 0x10) & (width != 0) & (cp != PLACEHOLDER);
            if CLUSTERS {
                eligible &= breaks(prev, cur) | (cp <= 0xFF);
            }
            if !eligible {
                break Stop::Done;
            }
            debug_assert!(width == 1 || width == 2);

            // SAFETY: each index is below `avail`, as checked just before.
            unsafe {
                if k + width > avail {
                    if k == avail {
                        break Stop::RowFull;
                    }
                    let bits = (*cells.add(k)).cval() & Cell::SIMPLE_MASK;
                    if bits != 0 && (!STYLED || bits != expected) {
                        break Stop::Done;
                    }
                    if STYLED {
                        n_default += usize::from(bits == 0);
                    }
                    break Stop::WideAtEdge;
                }

                let last = k + width - 1;
                let bits = (*cells.add(k)).cval() & Cell::SIMPLE_MASK;
                let bits_last = (*cells.add(last)).cval() & Cell::SIMPLE_MASK;
                if STYLED {
                    if (bits != expected && bits != 0) || (bits_last != expected && bits_last != 0)
                    {
                        break Stop::Restyle;
                    }
                    // For a narrow codepoint both are the same cell.
                    n_default +=
                        usize::from(bits == 0) + (usize::from(bits_last == 0) & (width - 1));
                } else if bits | bits_last != 0 {
                    break Stop::Restyle;
                }

                // The spacer first: a narrow codepoint overwrites it.
                *cells.add(last) = tail;
                *cells.add(k) = with_codepoint(wide[width - 1], cp);
            }
            k += width;
            p += 1;

            same = if cur.width == prev.width { same + 1 } else { 0 };
            prev = cur;
            if same >= Self::HOMOGENEOUS_MAX {
                break Stop::Done;
            }
        };

        (self.p, self.k, self.same) = (p, k, same);
        (self.prev, self.n_default) = (prev, n_default);
        stop
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test]
    fn latin1_prefix_stops_at_the_first_other_codepoint() {
        for len in 0..=20usize {
            let mut cps = vec![0x10u32; len];
            assert_eq!(latin1_prefix(&cps), len);
            for at in 0..len {
                for other in [0x00, 0x0F, 0x100, 0x1F600, u32::MAX] {
                    cps[at] = other;
                    assert_eq!(latin1_prefix(&cps), at, "{other:#x} at {at} of {len}");
                }
                cps[at] = 0xFF;
            }
        }
    }

    #[test]
    fn ideographs_are_wide_and_break_from_each_other() {
        let first = print_properties(*IDEOGRAPHS.start());
        for cp in IDEOGRAPHS {
            let props = print_properties(cp);
            assert_eq!(props.width, 2, "{cp:x}");
            assert_eq!(props.grapheme_break, first.grapheme_break, "{cp:x}");
        }
        assert!(breaks(first, first));
        assert!(!IDEOGRAPHS.contains(&PLACEHOLDER));
    }

    #[test]
    fn matching_cells_stops_at_the_first_other_cell() {
        let target = Cell::simple_check_expected(7);
        let other_style = Cell::from_cval(Cell::simple_check_expected(9));
        let mut linked = Cell::from_cval(target);
        linked.set_hyperlink(true);
        for len in 0..=13usize {
            let mut cells = vec![with_codepoint(target, 'a' as u32); len];
            // SAFETY: `cells` holds `len` cells.
            let count = |cells: &[Cell]| unsafe { matching_cells(cells.as_ptr(), len, target) };
            assert_eq!(count(&cells), len);
            for at in 0..len {
                for other in [other_style, linked] {
                    let old = std::mem::replace(&mut cells[at], other);
                    assert_eq!(count(&cells), at);
                    cells[at] = old;
                }
            }
        }
    }
}
