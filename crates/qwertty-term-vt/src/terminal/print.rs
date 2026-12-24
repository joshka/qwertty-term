//! The print path. Port of `Terminal.print` / `printCell` / `printWrap`
//! (`Terminal.zig:740-1301`).
//!
//! SCOPE: this ports the **non-grapheme-clustering** print path faithfully —
//! width computation (via `crate::unicode::codepoint_width`, the same tables
//! upstream uses), charset/single-shift mapping, soft-wrap, insert mode,
//! narrow/wide/spacer handling, and zero-width grapheme attach. The mode-2027
//! `grapheme_cluster` clustering block (`Terminal.zig:764-949`) is a marked
//! seam — see `TODO(chunk:terminal-print-grapheme)`.

use crate::charsets::{self, Charset};
use crate::page::ref_set::SetId;
use crate::page::size::CellCountInt;
use crate::page::style::DEFAULT_ID;
use crate::page::{Cell, ContentTag, SemanticContent, Wide};

use super::Terminal;
use crate::modes::Mode;

impl Terminal {
    /// Print a single codepoint. Port of `print`.
    pub fn print(&mut self, c: u32) {
        // If we're not on the main display, drop the char.
        if self.status_display != super::StatusDisplay::Main {
            return;
        }

        // The charset this character is printed with. A single shift applies to
        // exactly one character, so it is used up here whether the character
        // takes a cell or attaches to the previous one, as in xterm.
        let charset = {
            let state = &mut self.screen_mut().charset;
            let key = state.single_shift.take().unwrap_or(state.gl);
            state.charsets.get(key)
        };

        // Right margin depends on where the cursor is now. A cursor right of
        // the right margin prints up to the screen edge. Every `print_wrap`
        // moves the cursor inside the margins, so each one resets this.
        let mut right_limit = if self.screen().cursor.x > self.scrolling_region.right {
            self.cols
        } else {
            self.scrolling_region.right + 1
        };

        // Grapheme clustering (mode 2027). Ordered least-likely-first so we can
        // drop out fast. Port of `Terminal.zig:763-955`.
        if c > 255
            && self.modes.get(Mode::GraphemeCluster)
            && self.screen().cursor.x > 0
            && self.print_grapheme(c, right_limit)
        {
            return;
        }

        // Width: fast path for byte-sized chars.
        let width: usize = if c <= 0xFF {
            1
        } else {
            crate::unicode::codepoint_width(c) as usize
        };
        debug_assert!(width <= 2);

        // Zero-width: attach as grapheme to the previous cell.
        if width == 0 {
            self.print_zero_width(c);
            return;
        }

        // Printable char: save it for REP.
        self.previous_char = Some(c);

        // Soft-wrap first if pending.
        if self.screen().cursor.pending_wrap {
            if self.modes.get(Mode::Wraparound) {
                self.print_wrap();
                right_limit = self.scrolling_region.right + 1;
            } else {
                // Match xterm's consumption of a pending wrap.
                self.screen_mut().cursor.pending_wrap = false;
            }
        }

        // Insert mode: shift cells right if not at EOL.
        if self.modes.get(Mode::Insert)
            && (self.screen().cursor.x as usize + width) < self.cols as usize
        {
            self.insert_blanks(width);
        }

        match width {
            1 => {
                // write_cell marks the row dirty.
                self.print_cell(c, Wide::Narrow, charset);
            }
            2 => {
                if (right_limit - self.scrolling_region.left) > 1 {
                    if self.screen().cursor.x == right_limit - 1 {
                        // No room for the wide char at the edge.
                        if !self.modes.get(Mode::Wraparound) {
                            return;
                        }
                        if right_limit == self.cols {
                            // SAFETY: cursor row live.
                            unsafe {
                                (*self.screen().cursor.page_row).set_wrap(true);
                            }
                            self.write_cell(0, Wide::SpacerHead);
                        } else {
                            self.write_cell(0, Wide::Narrow);
                        }
                        self.print_wrap();
                        right_limit = self.scrolling_region.right + 1;
                    }
                    self.print_cell(c, Wide::Wide, charset);
                    self.screen_mut().cursor_right(1);
                    self.write_cell(0, Wide::SpacerTail);
                } else {
                    // 1-wide terminal; degenerate.
                    self.write_cell(0, Wide::Narrow);
                }
            }
            _ => unreachable!(),
        }

        // Pending-wrap at the column limit.
        if self.screen().cursor.x == right_limit - 1 {
            self.screen_mut().cursor.pending_wrap = true;
            return;
        }
        self.screen_mut().cursor_right(1);
    }

    /// Print a run of codepoints at once. Semantically identical to calling
    /// [`print`](Self::print) for each codepoint in order, but much faster
    /// because it batches cell writes and hoists per-codepoint checks out of
    /// the hot loop. Port of `printSlice`.
    ///
    /// The codepoints must all be printable (no C0 controls) — the VT stream
    /// only ever hands printable ground-state codepoints here. Runs that need
    /// special handling (wide chars, grapheme continuations, insert mode,
    /// charset mapping, hyperlinks, complex cells) fall back to the per-cp
    /// [`print`](Self::print) path.
    ///
    /// SCOPE: this port implements the **narrow** (width-1) fast path faithfully
    /// (`printSliceFill(.narrow, ...)`) — which covers the entire ASCII run and
    /// the narrow portion of mixed UTF-8 — and defers wide runs and every other
    /// case to `print`. The narrow path is the dominant throughput case (see
    /// `docs/analysis/perf.md`); wide runs remain correct via the fallback.
    pub fn print_slice(&mut self, cps: &[u32]) {
        let mut i = 0;
        while i < cps.len() {
            let consumed = self.print_slice_fast(&cps[i..]);
            if consumed > 0 {
                i += consumed;
                continue;
            }
            // Fast path can't handle cps[i]; print it the slow way, then retry.
            self.print(cps[i]);
            i += 1;
        }
    }

    /// [`print_slice`](Self::print_slice) for text that is all printable ASCII
    /// (0x20 to 0x7F), given as bytes. Port of `printSliceAscii`.
    pub fn print_slice_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.iter().all(|b| (0x20..=0x7F).contains(b)));
        let mut buf = [0u32; 256];
        for chunk in bytes.chunks(buf.len()) {
            for (dst, src) in buf.iter_mut().zip(chunk) {
                *dst = u32::from(*src);
            }
            self.print_slice(&buf[..chunk.len()]);
        }
    }

    /// Attempt to print a prefix of `cps` via the batched fast path.
    /// Returns the number of codepoints consumed (0 => caller must use `print`).
    /// Port of `printSliceFast`: dispatches to the width-specialized
    /// [`print_slice_fill`](Self::print_slice_fill) (narrow / wide).
    fn print_slice_fast(&mut self, cps: &[u32]) -> usize {
        // Only the main display is supported.
        if self.status_display != super::StatusDisplay::Main {
            return 0;
        }
        // Insert mode shifts cells per-print; wraparound must be on so the
        // row-fill below can assume soft-wrap semantics (it's the default).
        if self.modes.get(Mode::Insert) {
            return 0;
        }
        if !self.modes.get(Mode::Wraparound) {
            return 0;
        }

        let screen = self.screen();
        // Charset must map ASCII/UTF-8 as-is (no active DEC special / SS).
        if screen.charset.single_shift.is_some() {
            return 0;
        }
        match screen.charset.charsets.get(screen.charset.gl) {
            Charset::Utf8 | Charset::Ascii => {}
            _ => return 0,
        }
        // Hyperlinks need per-cell map bookkeeping.
        if screen.cursor.hyperlink_id != 0 {
            return 0;
        }

        let grapheme_cluster = self.modes.get(Mode::GraphemeCluster);
        // When clustering is on with a left margin, print() consults the cell
        // left of the margin after wrapping; restrict to [0x10, 0xFF] then.
        let allow_unicode = !grapheme_cluster || self.scrolling_region.left == 0;

        let cp0 = cps[0];
        if cp0 <= 0xFF {
            // C0 controls aren't printable; the stream routes them to execute,
            // but be safe (print_slice is a crate API).
            if cp0 < 0x10 {
                return 0;
            }
            // [0x10, 0xFF] is always narrow and never clusters.
            return self.print_slice_fill::<false>(cps, grapheme_cluster, allow_unicode);
        }

        if !allow_unicode {
            return 0;
        }
        // The Kitty graphics placeholder requires row bookkeeping (setting
        // `kitty_virtual_placeholder`) that only happens in `print_cell`; defer
        // to the slow path. Port of `Terminal.zig:431-434` / `printSliceEligible`.
        if cp0 == crate::kitty::unicode::PLACEHOLDER {
            return 0;
        }
        // First cp > 0xFF needs care under clustering: print() examines the
        // previous cell/pending-wrap state we can't cheaply reason about; only
        // take it when the cursor is at column 0 with no pending wrap.
        if grapheme_cluster && (self.screen().cursor.pending_wrap || self.screen().cursor.x != 0) {
            return 0;
        }
        // Dispatch by width class: narrow (width 1) or wide (width 2). The
        // width is a runtime value while `print_slice_fill` is specialized on
        // the const-generic width, so this selects the instantiation. Anything
        // else (zero-width combining marks etc.) defers to `print`.
        match crate::unicode::codepoint_width(cp0) {
            1 => self.print_slice_fill::<false>(cps, grapheme_cluster, allow_unicode),
            2 => self.print_slice_fill::<true>(cps, grapheme_cluster, allow_unicode),
            _ => 0,
        }
    }

    /// The row-filling batch, specialized on width class at compile time.
    /// `WIDE == false` fills narrow (width-1) cells one per codepoint;
    /// `WIDE == true` fills wide (width-2) codepoints as `(wide, spacer_tail)`
    /// cell pairs, with spacer-head handling at the right edge. The first
    /// codepoint is validated by the caller. Port of the comptime-specialized
    /// `printSliceFill(width, ...)` (47e26df60; the narrow-only bulk style
    /// path is cb2d78587).
    fn print_slice_fill<const WIDE: bool>(
        &mut self,
        cps: &[u32],
        grapheme_cluster: bool,
        allow_unicode: bool,
    ) -> usize {
        use crate::unicode::{BreakState, grapheme_break};

        // Cells occupied per codepoint of this width class.
        let cells_per_cp: usize = if WIDE { 2 } else { 1 };
        let expected_width = cells_per_cp as u8;

        // Determine the run of same-width-class batchable codepoints. For cps
        // after the first, the previous cp in the run is always written as a
        // fresh single-codepoint cell, so the grapheme-break check is exact.
        let run_len: usize = {
            let mut r = cps.len();
            let mut idx = 1;
            while idx < cps.len() {
                // Vector-skip the leading run of always-narrow Latin-1 printables
                // [0x10, 0xFF] (never cluster): these would each hit the
                // `continue` just below, so a prescan advances over them a whole
                // vector at a time and the scalar checks resume at the boundary
                // codepoint (handling the wider / grapheme cases exactly). This
                // is a read-only prefix scan; a wrong length is caught by the
                // differential oracle (wrong cells filled). Narrow class only —
                // a Latin-1 codepoint can never be width 2.
                if !WIDE {
                    idx += latin1_narrow_prefix(&cps[idx..]);
                    if idx >= cps.len() {
                        break;
                    }
                }
                let cp = cps[idx];
                // [0x10, 0xFF] is always narrow (width 1) and never clusters.
                if !WIDE && (0x10..=0xFF).contains(&cp) {
                    idx += 1;
                    continue;
                }
                if cp > 0xFF
                    && allow_unicode
                    && cp != crate::kitty::unicode::PLACEHOLDER
                    && crate::unicode::codepoint_width(cp) == expected_width
                {
                    if !grapheme_cluster {
                        idx += 1;
                        continue;
                    }
                    let mut state = BreakState::Default;
                    if grapheme_break(cps[idx - 1], cp, &mut state) {
                        idx += 1;
                        continue;
                    }
                }
                r = idx;
                break;
            }
            r
        };
        debug_assert!(run_len > 0);

        let cp_shift = Cell::CONTENT_BIT_OFFSET;
        let mut printed: usize = 0;

        'outer: while printed < run_len {
            // Soft-wrap first so the cursor is on the row/col to receive cps.
            if self.screen().cursor.pending_wrap {
                self.print_wrap();
            }

            let right_limit = if self.screen().cursor.x > self.scrolling_region.right {
                self.cols
            } else {
                self.scrolling_region.right + 1
            };

            // A degenerate 1-wide region can't hold a wide char; print() has
            // special handling, so defer the rest to it.
            if WIDE && (right_limit - self.scrolling_region.left) <= 1 {
                break 'outer;
            }

            let cursor_x = self.screen().cursor.x;
            let avail = (right_limit - cursor_x) as usize;
            debug_assert!(avail > 0);

            let style_id = self.screen().cursor.style_id;
            // Build the narrow template bits (codepoint 0, will OR each cp in).
            let template_bits: u64 = {
                let mut t = Cell::default();
                t.set_content_tag(ContentTag::Codepoint);
                t.set_style_id(style_id);
                t.set_wide(Wide::Narrow);
                t.set_protected(self.screen().cursor.protected);
                t.set_semantic_content(self.screen().cursor.semantic_content);
                t.cval()
            };
            let check_expected = Cell::simple_check_expected(style_id);

            // SAFETY: the cursor cell/page pointers are live and the run stays
            // within [cursor.x, right_limit) of the current row.
            let base_cell = self.screen().cursor.page_cell;
            let page = unsafe { self.screen().cursor_page() };
            let mem = unsafe { (*page).memory_mut() };

            // Wide char with only one cell left in the row: print() writes a
            // spacer head (or a blank narrow cell inside a right margin) and
            // wraps. We require a simple destination cell; else fall back.
            if WIDE && avail == 1 {
                let bits = unsafe { (*base_cell).cval() };
                if (bits & Cell::SIMPLE_MASK) != check_expected {
                    break 'outer;
                }
                let spacer_bits = if right_limit == self.cols {
                    // SAFETY: cursor row live.
                    unsafe {
                        (*self.screen().cursor.page_row).set_wrap(true);
                    }
                    let mut c = Cell::from_cval(template_bits);
                    c.set_wide(Wide::SpacerHead);
                    c.cval()
                } else {
                    template_bits // blank narrow cell inside a right margin
                };
                // SAFETY: cursor row live; base_cell is the current cell.
                unsafe {
                    (*self.screen().cursor.page_row).mark_written();
                    if style_id != DEFAULT_ID {
                        (*self.screen().cursor.page_row).set_styled(true);
                    }
                    *base_cell = Cell::from_cval(spacer_bits);
                }
                self.print_wrap();
                continue 'outer;
            }

            // Cells we can write into this row (whole codepoints only).
            let count = (avail / cells_per_cp).min(run_len - printed);
            debug_assert!(count > 0);
            let cell_count = count * cells_per_cp;

            // Wide cells always come in (wide, spacer_tail) pairs.
            let wide_bits: u64 = if WIDE {
                let mut w = Cell::from_cval(template_bits);
                w.set_wide(Wide::Wide);
                w.cval()
            } else {
                0
            };
            let spacer_tail_bits: u64 = if WIDE {
                let mut s = Cell::from_cval(template_bits);
                s.set_wide(Wide::SpacerTail);
                s.cval()
            } else {
                0
            };

            let mut k = 0usize; // cells written this row
            'fill: while k < cell_count {
                // Find the run of simple cells (branch-free store below). A
                // vector prescan skips the matching cells two at a time; the
                // scalar loop then pinpoints the boundary within the last pair.
                // SAFETY: cells `[k, cell_count)` from `base_cell` are within the
                // current row.
                // A blank row holds only zero cells, so each one is simple once it
                // has a reference to our style.
                let mut simple = if k == 0 && unsafe { (*self.screen().cursor.page_row).blank() } {
                    if style_id != DEFAULT_ID {
                        // SAFETY: mem is the owning page's base; style_id is the
                        // cursor's live style.
                        unsafe {
                            (*page).styles().use_multiple(
                                mem,
                                style_id,
                                SetId::from_usize(cell_count),
                            );
                        }
                    }
                    cell_count
                } else {
                    k + unsafe {
                        simple_cell_prefix(
                            base_cell.add(k),
                            cell_count - k,
                            Cell::SIMPLE_MASK,
                            check_expected,
                        )
                    }
                };
                while simple < cell_count {
                    let bits = unsafe { (*base_cell.add(simple)).cval() };
                    if (bits & Cell::SIMPLE_MASK) != check_expected {
                        break;
                    }
                    simple += 1;
                }

                if WIDE {
                    // Only whole (wide, spacer_tail) pairs can be written. `k`
                    // is always even in the WIDE path (every write advances by a
                    // full pair), so iterate by codepoint with a running cell
                    // pointer rather than recomputing `idx / 2` each step.
                    let pairs = (simple - k) / 2;
                    let cp_start = printed + k / 2;
                    // SAFETY: `k <= simple <= cell_count`, and `cell_count`
                    // cells from `base_cell` are within the current row.
                    let mut dst = unsafe { base_cell.add(k) };
                    for p in 0..pairs {
                        let bits = wide_bits | ((cps[cp_start + p] as u64) << cp_shift);
                        unsafe {
                            *dst = Cell::from_cval(bits);
                            *dst.add(1) = Cell::from_cval(spacer_tail_bits);
                            dst = dst.add(2);
                        }
                    }
                    k += pairs * 2;
                } else {
                    for idx in k..simple {
                        let bits = template_bits | ((cps[printed + idx] as u64) << cp_shift);
                        unsafe {
                            *base_cell.add(idx) = Cell::from_cval(bits);
                        }
                    }
                    k = simple;
                }
                if k >= cell_count {
                    break;
                }

                // Bulk path (narrow only) for runs of cells that differ from
                // the expected simple cell only by their style id: the common
                // case when styled text overwrites previously styled (or
                // default) rows, e.g. TUI redraws. One scan finds the run of
                // identical old styles, the ref counts are fixed with a single
                // release_multiple/use_multiple pair, and the cells get the
                // same branch-free fill. Port of printSliceFill's bulk path
                // (cb2d78587). Cells with graphemes, hyperlinks, or wide
                // content still fall through to the general path below.
                if !WIDE {
                    let old_bits = unsafe { (*base_cell.add(k)).cval() };
                    let first = old_bits & Cell::SIMPLE_MASK;
                    let old_style = unsafe { (*base_cell.add(k)).style_id() };
                    if first == Cell::simple_check_expected(old_style) {
                        // A plain narrow cell with style_id == cursor style
                        // would have passed the simple check above.
                        debug_assert!(old_style != style_id);

                        // Find the run of cells with identical masked bits.
                        // Same vector prescan (two cells at a time) as the simple
                        // scan above; the scalar loop finishes the boundary pair.
                        // SAFETY: cells `[k + 1, cell_count)` are within the row.
                        let mut m = k
                            + 1
                            + unsafe {
                                simple_cell_prefix(
                                    base_cell.add(k + 1),
                                    cell_count - (k + 1),
                                    Cell::SIMPLE_MASK,
                                    first,
                                )
                            };
                        while m < cell_count {
                            let bits = unsafe { (*base_cell.add(m)).cval() };
                            if (bits & Cell::SIMPLE_MASK) != first {
                                break;
                            }
                            m += 1;
                        }

                        // Fix up the style ref counts for the whole run at
                        // once. Each old cell held a reference to old_style,
                        // so the bulk release is safe by construction.
                        let n = m - k;
                        if old_style != DEFAULT_ID {
                            // SAFETY: mem is the owning page's base; old_style
                            // is live with ref_count >= n (one per cell).
                            unsafe {
                                (*page).styles().release_multiple(
                                    mem,
                                    old_style,
                                    SetId::from_usize(n),
                                );
                            }
                        }
                        if style_id != DEFAULT_ID {
                            // SAFETY: same page base; style_id is the cursor's
                            // live style reference.
                            unsafe {
                                (*page)
                                    .styles()
                                    .use_multiple(mem, style_id, SetId::from_usize(n));
                            }
                        }

                        for idx in k..m {
                            let bits = template_bits | ((cps[printed + idx] as u64) << cp_shift);
                            unsafe {
                                *base_cell.add(idx) = Cell::from_cval(bits);
                            }
                        }
                        k = m;
                        continue 'fill;
                    }
                }

                // General path for the cell(s) that failed the masked check.
                // Anything needing cleanup (wide/spacer, grapheme, hyperlink)
                // in either cell of the pair falls back to print().
                for offset in 0..cells_per_cp {
                    let cell = unsafe { &*base_cell.add(k + offset) };
                    if cell.wide() != Wide::Narrow || cell.has_grapheme() || cell.hyperlink() {
                        break 'fill;
                    }
                }
                // Style-only mismatch: adjust ref counts per cell, then write.
                for offset in 0..cells_per_cp {
                    let cell_style = unsafe { (*base_cell.add(k + offset)).style_id() };
                    if cell_style != style_id {
                        if cell_style != DEFAULT_ID {
                            // SAFETY: mem is the owning page's base; id is live.
                            unsafe {
                                (*page).styles().release(mem, cell_style);
                            }
                        }
                        if style_id != DEFAULT_ID {
                            // SAFETY: same page base; style_id is the cursor's live id.
                            unsafe {
                                (*page).styles().use_id(mem, style_id);
                            }
                        }
                    }
                }
                if WIDE {
                    let bits = wide_bits | ((cps[printed + k / 2] as u64) << cp_shift);
                    unsafe {
                        *base_cell.add(k) = Cell::from_cval(bits);
                        *base_cell.add(k + 1) = Cell::from_cval(spacer_tail_bits);
                    }
                } else {
                    let bits = template_bits | ((cps[printed + k] as u64) << cp_shift);
                    unsafe {
                        *base_cell.add(k) = Cell::from_cval(bits);
                    }
                }
                k += cells_per_cp;
            }

            if k > 0 {
                debug_assert_eq!(k % cells_per_cp, 0);
                // SAFETY: cursor row live.
                unsafe {
                    (*self.screen().cursor.page_row).mark_written();
                    if style_id != DEFAULT_ID {
                        (*self.screen().cursor.page_row).set_styled(true);
                    }
                }
                self.previous_char = Some(cps[printed + k / cells_per_cp - 1]);
                printed += k / cells_per_cp;

                // Advance the cursor. If we filled through the right limit, the
                // cursor stays on the last cell with pending_wrap set.
                if (cursor_x as usize + k) >= right_limit as usize {
                    debug_assert_eq!(cursor_x as usize + k, right_limit as usize);
                    self.screen_mut().cursor_right((k - 1) as CellCountInt);
                    self.screen_mut().cursor.pending_wrap = true;
                } else {
                    self.screen_mut().cursor_right(k as CellCountInt);
                }
            }

            // A cell needed the slow path: cursor is exactly on it; return so
            // the caller prints the next cp via print().
            if k < cell_count {
                break 'outer;
            }
        }

        self.screen().assert_integrity();
        printed
    }

    /// The mode-2027 grapheme-clustering branch of `print`. Returns `true` if
    /// `c` was consumed (attached to the previous grapheme cluster), `false` if
    /// the caller should fall through to the normal width path. Port of
    /// `Terminal.zig:766-955`.
    fn print_grapheme(&mut self, c: u32, mut right_limit: CellCountInt) -> bool {
        use crate::unicode::{
            BreakState, GraphemeWidthEffect, grapheme_break, grapheme_width_effect,
        };

        // Determine the previous cell (`prev`) and how far left of the cursor it
        // is (`left`). If we are NOT at a grapheme break, `c` combines with it.
        let wraparound = self.modes.get(Mode::Wraparound);
        // SAFETY: cursor pointers live throughout the block.
        unsafe {
            let left: CellCountInt = if wraparound {
                CellCountInt::from(!self.screen().cursor.pending_wrap)
            } else if self.screen().cursor.x != right_limit - 1 {
                1
            } else {
                CellCountInt::from((*self.screen().cursor.page_cell).codepoint() == 0)
            };

            let immediate = self.screen().cursor_cell_left(left);
            let (mut prev_cell, prev_left) = if (*immediate).wide() == Wide::SpacerTail {
                (self.screen().cursor_cell_left(left + 1), left + 1)
            } else {
                (immediate, left)
            };

            // Empty cell: a grapheme break; fall through.
            if (*prev_cell).codepoint() == 0 {
                return false;
            }

            // Run the grapheme break state machine over prev's cluster + c.
            let mut previous_codepoint = (*prev_cell).codepoint();
            let grapheme_break_result = {
                let mut state = BreakState::Default;
                if (*prev_cell).has_grapheme() {
                    let page = self.screen().cursor_page();
                    if let Some(cps) = (*page).lookup_grapheme(prev_cell) {
                        for &cp2 in &*cps {
                            // Feed every stored codepoint through the grapheme
                            // state machine so it resets its context at existing
                            // boundaries before we test `c`. The call's effect on
                            // `&state` (and advancing `previous_codepoint`) is
                            // load-bearing. We must NOT assert no-break here: with
                            // mode 2027 disabled, zero-width codepoints are
                            // attached WITHOUT applying grapheme boundary rules,
                            // so enabling the mode later leaves cells that
                            // legitimately contain one or more breaks. The old
                            // `debug_assert!(!did_break)` panicked on that valid
                            // sequence in debug/test builds. Port of upstream
                            // b287f6d1a (`assert(!graphemeBreak(...))` ->
                            // `_ = graphemeBreak(...)`).
                            let _ = grapheme_break(previous_codepoint, cp2, &mut state);
                            previous_codepoint = cp2;
                        }
                    }
                }
                grapheme_break(previous_codepoint, c, &mut state)
            };

            // A break means c starts a new cell: fall through.
            if grapheme_break_result {
                return false;
            }

            // c is part of the previous grapheme. Apply the width effect.
            match grapheme_width_effect(previous_codepoint, c) {
                GraphemeWidthEffect::Ignore => return true,
                GraphemeWidthEffect::NoChange => {}
                GraphemeWidthEffect::Wide => {
                    if (*prev_cell).wide() != Wide::Wide {
                        // Move the cursor back to the previous cell.
                        self.screen_mut().cursor_left(prev_left);

                        if self.screen().cursor.x == right_limit - 1 {
                            if !wraparound {
                                return true;
                            }
                            let row_wrap = right_limit == self.cols;
                            if row_wrap {
                                (*self.screen().cursor.page_row).set_wrap(true);
                            }

                            let prev_cp = (*prev_cell).codepoint();
                            // Copy the grapheme codepoints, since overwriting
                            // the cell frees them.
                            let prev_grapheme: Vec<u32> = if (*prev_cell).has_grapheme() {
                                let page = self.screen().cursor_page();
                                (*page)
                                    .lookup_grapheme(prev_cell)
                                    .map(|cps| (*cps).to_vec())
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };

                            self.write_cell(
                                0,
                                if row_wrap {
                                    Wide::SpacerHead
                                } else {
                                    Wide::Narrow
                                },
                            );
                            self.print_wrap();
                            right_limit = self.scrolling_region.right + 1;
                            self.write_cell(prev_cp, Wide::Wide);
                            for cp in prev_grapheme {
                                // Growing the page moves the cell, so read it
                                // through the cursor every time.
                                let cell = self.screen().cursor.page_cell;
                                if self.screen_mut().append_grapheme(cell, cp).is_err() {
                                    break;
                                }
                            }
                        } else {
                            (*prev_cell).set_wide(Wide::Wide);
                        }

                        // Write the spacer tail after the (now wide) prev cell.
                        self.screen_mut().cursor_right(1);
                        self.write_cell(0, Wide::SpacerTail);

                        // Writing the spacer can grow the page to make room for
                        // the cursor hyperlink, which moves every cell. The
                        // cursor is on the spacer tail, so the wide cell is the
                        // one to its left.
                        prev_cell = self.screen().cursor_cell_left(1);

                        // Advance beyond the spacer.
                        if self.screen().cursor.x == right_limit - 1 {
                            self.screen_mut().cursor.pending_wrap = true;
                        } else {
                            self.screen_mut().cursor_right(1);
                        }
                    }
                }
                GraphemeWidthEffect::Narrow => {
                    if (*prev_cell).wide() == Wide::Wide {
                        (*prev_cell).set_wide(Wide::Narrow);

                        // Remove the wide spacer tail. The previous cell may be
                        // under the cursor, so locate the tail from the wide
                        // base rather than from the cursor distance.
                        let prev_x = self.screen().cursor.x - prev_left;
                        if prev_x < self.cols - 1 {
                            (*prev_cell.add(1)).set_wide(Wide::Narrow);
                        }

                        // Place the cursor one cell after the now-narrow base,
                        // clamped to the right edge.
                        self.screen_mut().cursor.pending_wrap = false;
                        self.screen_mut()
                            .cursor_horizontal_absolute((prev_x + 1).min(right_limit - 1));
                    }
                }
            }

            self.screen_mut().cursor_mark_dirty();
            let _ = self.screen_mut().append_grapheme(prev_cell, c);
            true
        }
    }

    /// Attach a zero-width codepoint to the previous cell. Port of the width-0
    /// branch of `print` (`Terminal.zig:962-1012`).
    fn print_zero_width(&mut self, c: u32) {
        // With grapheme clustering we ignore lone zero-width chars.
        if self.modes.get(Mode::GraphemeCluster) {
            return;
        }

        let left: CellCountInt =
            if self.modes.get(Mode::Wraparound) && self.screen().cursor.pending_wrap {
                0
            } else {
                1
            };

        // Malformed: zero-width at col 0 with no prior char.
        if self.screen().cursor.x == 0 && left == 1 {
            return;
        }

        // SAFETY: cursor pointers live; left <= cursor.x by the guard above.
        unsafe {
            let immediate = self.screen().cursor_cell_left(left);
            let prev = if (*immediate).wide() != Wide::SpacerTail {
                immediate
            } else {
                self.screen().cursor_cell_left(left + 1)
            };

            if !(*prev).has_text() {
                return;
            }

            // VS15/VS16 only attach to an emoji base.
            if c == 0xFE0F || c == 0xFE0E {
                let base = (*prev).codepoint();
                if crate::unicode::properties(base).grapheme_break
                    != crate::unicode::GraphemeBreakClass::ExtendedPictographic
                {
                    return;
                }
            }

            // ENGINE BUG FIX (M1 backfill): this previously called the raw
            // `Page::append_grapheme` directly, bypassing
            // `Screen::append_grapheme`'s grow-and-retry-on-OOM logic (and
            // silently discarding the error). Upstream's zero-width path
            // (`Terminal.zig:1107`, `printCell`) goes through
            // `self.screens.active.appendGrapheme`, same as the other two
            // call sites in this file (`print_grapheme` / print.rs:483,543).
            // Without growth, a page whose grapheme allocator fills up (e.g.
            // long Zalgo-style combining-mark runs) would just silently stop
            // attaching further combining codepoints forever. Caught by
            // porting "Terminal: input glitch text" (Terminal.zig), which
            // hangs forever waiting for grapheme capacity to grow if the
            // append is dropped on OOM instead of retried after growing.
            let _ = self.screen_mut().append_grapheme(prev, c);
        }
    }

    /// Print `unmapped_c` into the cursor cell, mapped through `set`, the
    /// charset `print` chose for it. Spacers and already-mapped characters use
    /// [`write_cell`](Self::write_cell) instead. Port of `printCell`.
    #[inline(always)]
    fn print_cell(&mut self, unmapped_c: u32, wide: Wide, set: Charset) {
        // The tables only cover 0x00-0xFF. Like xterm, anything above prints
        // as is, which also keeps it at the width it was measured with.
        let c = if set == Charset::Utf8 || set == Charset::Ascii || unmapped_c > u8::MAX as u32 {
            unmapped_c
        } else {
            charsets::table(set)[unmapped_c as usize] as u32
        };
        self.write_cell(c, wide);
    }

    /// Write `c` into the cursor cell as it is, without a charset. Port of
    /// `writeCell`.
    #[inline(always)]
    fn write_cell(&mut self, mapped: u32, wide: Wide) {
        // Done here rather than in callers so that every write is covered,
        // including the spacer head written before a wide char wraps.
        self.screen_mut().cursor_mark_dirty();

        // SAFETY: cursor pointers live throughout.
        unsafe {
            let cell = self.screen().cursor.page_cell;

            // Clear wide-partner cells if the wide property changes.
            if (*cell).wide() != wide {
                self.print_cell_fix_wide(cell);
            }

            // Clear prior grapheme data.
            if (*cell).has_grapheme() {
                let page = self.screen().cursor_page();
                (*page).clear_grapheme(cell);
                (*page).update_row_grapheme_flag(self.screen().cursor.page_row);
            }

            // Release the old style ref if the id changes.
            let cursor_style_id = self.screen().cursor.style_id;
            let style_changed = (*cell).style_id() != cursor_style_id;
            if style_changed && (*cell).style_id() != DEFAULT_ID {
                let page = self.screen().cursor_page();
                let mem = (*page).memory_mut();
                (*page).styles().release(mem, (*cell).style_id());
            }

            let had_hyperlink = (*cell).hyperlink();

            // Write the cell.
            let mut new_cell = Cell::default();
            new_cell.set_content_tag(ContentTag::Codepoint);
            new_cell.set_codepoint(mapped);
            new_cell.set_style_id(cursor_style_id);
            new_cell.set_wide(wide);
            new_cell.set_protected(self.screen().cursor.protected);
            new_cell.set_semantic_content(self.screen().cursor.semantic_content);
            *cell = new_cell;
            // Repairing a wide partner can clear the entire row after the dirty mark.
            (*self.screen().cursor.page_row).mark_written();

            // Use the new style ref.
            if style_changed && cursor_style_id != DEFAULT_ID {
                let page = self.screen().cursor_page();
                let mem = (*page).memory_mut();
                (*page).styles().use_id(mem, cursor_style_id);
                (*self.screen().cursor.page_row).set_styled(true);
            }

            // If this is a Kitty unicode placeholder, mark the row so the
            // renderer can find rows with these much faster. Port of
            // `Terminal.zig:1332-1339`.
            if mapped == crate::kitty::unicode::PLACEHOLDER {
                (*self.screen().cursor.page_row).set_kitty_virtual_placeholder(true);
            }

            // Re-apply the active hyperlink, or clear a stale one.
            if self.screen().cursor.hyperlink_id > 0 {
                let _ = self.screen_mut().cursor_set_hyperlink();
            } else if had_hyperlink {
                let page = self.screen().cursor_page();
                (*page).clear_hyperlink(cell);
                (*page).update_row_hyperlink_flag(self.screen().cursor.page_row);
            }
        }
    }

    /// Clear the wide-partner cells of the target when the wide property is
    /// changing. Port of the `cell.wide != wide` block of `printCell`.
    ///
    /// # Safety
    /// `cell` must be the live cursor cell.
    unsafe fn print_cell_fix_wide(&mut self, cell: *mut Cell) {
        unsafe {
            match (*cell).wide() {
                Wide::Narrow => {}
                Wide::Wide => {
                    if self.screen().cursor.x >= self.cols - 1 {
                        return;
                    }
                    let spacer = self.screen().cursor_cell_right(1);
                    let page = self.screen().cursor_page();
                    let row = self.screen().cursor.page_row;
                    // clear a single cell to the right (the spacer tail).
                    let x = self.screen().cursor.x as usize + 1;
                    self.screen_mut().clear_cells_page(page, row, x, x + 1);
                    let _ = spacer;
                    self.clear_stale_spacer_head();
                }
                Wide::SpacerTail => {
                    debug_assert!(self.screen().cursor.x > 0);
                    // So integrity checks pass while we clear the wide head to
                    // our left; the subsequent print overwrites this cell
                    // anyway. Mirrors Terminal.zig:1166's runtime_safety gate.
                    // Gated on the feature that enables the integrity scans
                    // (NOT debug_assertions): the scans run in release too
                    // when opted in, and skipping the fixup there trips
                    // InvalidSpacerTailLocation (ADR 0001).
                    #[cfg(feature = "slow_runtime_safety")]
                    (*self.screen_mut().cursor.page_cell).set_wide(Wide::Narrow);
                    let page = self.screen().cursor_page();
                    let row = self.screen().cursor.page_row;
                    let x = self.screen().cursor.x as usize - 1;
                    self.screen_mut().clear_cells_page(page, row, x, x + 1);
                    self.clear_stale_spacer_head();
                }
                Wide::SpacerHead => {}
            }
        }
    }

    /// Clear a stale spacer_head at the end of the previous row when a wide
    /// char near the left edge is overwritten. Port of the `cursorCellEndOfPrev`
    /// cleanup in `printCell`.
    pub(super) fn clear_stale_spacer_head(&mut self) {
        if self.screen().cursor.y == 0 || self.screen().cursor.x > 1 {
            return;
        }
        // SAFETY: y > 0, so a previous row exists; end-of-prev is at cols-1.
        unsafe {
            let pin_up = (*self.screen().cursor.page_pin).up(1).unwrap();
            let page = pin_up.page();
            let (row, _) = pin_up.row_and_cell();
            let cells = (*page).get_cells(row) as *mut Cell;
            // Use the reached page's OWN width, not the global desired width:
            // incomplete reflow can leave the previous page narrower, and
            // indexing it at the global `cols - 1` reads out of bounds. Port
            // of upstream a55850c98 (`page_pin.node.cols() - 1`).
            let end_cell = cells.add(((*page).size.cols - 1) as usize);
            if (*end_cell).wide() == Wide::SpacerHead {
                (*end_cell).set_wide(Wide::Narrow);
            }
        }
    }

    /// Soft-wrap to the next line. Port of `printWrap`.
    fn print_wrap(&mut self) {
        let mark_wrap = self.screen().cursor.x == self.cols - 1;
        if mark_wrap {
            // SAFETY: cursor row live.
            unsafe {
                (*self.screen().cursor.page_row).set_wrap(true);
            }
        }

        let old_semantic = self.screen().cursor.semantic_content;
        let old_semantic_clear = self.screen().cursor.semantic_content_clear_eol;

        self.index();
        let left = self.scrolling_region.left;
        self.screen_mut().cursor_horizontal_absolute(left);

        self.screen_mut().cursor.semantic_content = old_semantic;
        self.screen_mut().cursor.semantic_content_clear_eol = old_semantic_clear;
        if old_semantic == SemanticContent::Prompt {
            // SAFETY: cursor row live.
            unsafe {
                (*self.screen().cursor.page_row)
                    .set_semantic_prompt(crate::page::SemanticPrompt::PromptContinuation);
            }
        }

        if mark_wrap {
            // SAFETY: cursor row live.
            unsafe {
                (*self.screen().cursor.page_row).set_wrap_continuation(true);
            }
        }
        self.screen().assert_integrity();
    }
}

/// Vector prescan for the narrow [`Terminal::print_slice_fill`] `run_len` loop:
/// advance over codepoints in `[0x10, 0xFF]` (the always-narrow, never-clustering
/// Latin-1 printable range) a whole vector at a time, stopping at the first
/// vector that contains a codepoint outside that range. Returns the number of
/// leading in-range codepoints proven so far (a multiple of the vector width on
/// NEON); the caller's scalar loop resumes there to pinpoint the exact boundary
/// and handle the wider / grapheme cases. Returns 0 on targets without a vector
/// implementation, leaving the scalar loop to do all the work. Same shape as the
/// stream layer's `apc_scan_prefix` (8c523ed03).
#[inline]
fn latin1_narrow_prefix(cps: &[u32]) -> usize {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        // SAFETY: Advanced SIMD (NEON) is mandatory in the ARMv8-A baseline, so
        // the intrinsics are always available on aarch64 — no runtime feature
        // detection needed. All loads are bounded by the `end + 4 <= len` guard
        // inside the function. Excluded under Miri, which does not model these
        // intrinsics; the scalar loop covers the same codepoints there.
        unsafe { latin1_narrow_prefix_neon(cps) }
    }
    #[cfg(not(all(target_arch = "aarch64", not(miri))))]
    {
        let _ = cps;
        0
    }
}

/// NEON implementation of [`latin1_narrow_prefix`]. Processes 4 codepoints
/// (`u32` lanes) per iteration.
///
/// # Safety
///
/// Requires the `neon` target feature, which is guaranteed on all `aarch64`
/// targets (mandatory in ARMv8-A). Reads only within `cps` (each load is guarded
/// by `end + 4 <= cps.len()`).
#[cfg(all(target_arch = "aarch64", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn latin1_narrow_prefix_neon(cps: &[u32]) -> usize {
    use std::arch::aarch64::*;

    let mut end = 0;
    let len = cps.len();
    // Inclusive range bounds [0x10, 0xFF], splatted across the four lanes.
    let lo = vdupq_n_u32(0x10);
    let hi = vdupq_n_u32(0xFF);

    while end + 4 <= len {
        // SAFETY: `end + 4 <= len` guarantees 4 readable codepoints at `end`.
        let v = unsafe { vld1q_u32(cps.as_ptr().add(end)) };
        // A lane is in range iff `cp >= 0x10 && cp <= 0xFF`. Each compare yields
        // all-ones for matching lanes, zero otherwise; AND them per lane.
        let in_range = vandq_u32(vcgeq_u32(v, lo), vcleq_u32(v, hi));
        // Horizontal min: zero iff any lane was out of range. Stop the prescan on
        // that vector and let the scalar loop pinpoint the boundary within it.
        if vminvq_u32(in_range) == 0 {
            break;
        }
        end += 4;
    }
    end
}

/// Vector prescan for the two [`Terminal::print_slice_fill`] cell scans: count
/// the leading cells at `base` (up to `len`) whose masked content
/// `cval() & mask` equals `target`, stopping at the first cell that differs.
/// Returns a count (a multiple of the vector width on NEON); the caller's scalar
/// loop resumes there to pinpoint the exact boundary. Returns 0 on targets
/// without a vector implementation. Same shape as [`latin1_narrow_prefix`] but
/// over the `u64` cell words. `Cell` is `#[repr(transparent)]` over `u64`, so a
/// cell load reads exactly `cval()`.
///
/// # Safety
///
/// `base` must be valid for reads of `len` [`Cell`]s.
#[inline]
unsafe fn simple_cell_prefix(base: *const Cell, len: usize, mask: u64, target: u64) -> usize {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        // SAFETY: NEON is mandatory on aarch64; loads are bounded by
        // `end + 2 <= len` and the caller's validity guarantee. Excluded under
        // Miri, which does not model these intrinsics.
        unsafe { simple_cell_prefix_neon(base, len, mask, target) }
    }
    #[cfg(not(all(target_arch = "aarch64", not(miri))))]
    {
        let _ = (base, len, mask, target);
        0
    }
}

/// NEON implementation of [`simple_cell_prefix`]. Processes 2 cells (`u64`
/// lanes) per iteration.
///
/// # Safety
///
/// Requires the `neon` target feature (guaranteed on all `aarch64`). Reads only
/// within `base[..len]` (each load is guarded by `end + 2 <= len`); `Cell` is
/// `#[repr(transparent)]` over `u64`, so the reinterpret to `*const u64` is
/// sound.
#[cfg(all(target_arch = "aarch64", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn simple_cell_prefix_neon(base: *const Cell, len: usize, mask: u64, target: u64) -> usize {
    use std::arch::aarch64::*;

    let mut end = 0;
    let vmask = vdupq_n_u64(mask);
    let vtarget = vdupq_n_u64(target);

    while end + 2 <= len {
        // SAFETY: `end + 2 <= len` guarantees 2 readable cells at `base + end`.
        let v = unsafe { vld1q_u64(base.add(end) as *const u64) };
        let masked = vandq_u64(v, vmask);
        // Per-lane equality: all-ones where the masked cell equals `target`.
        let eq = vceqq_u64(masked, vtarget);
        // Both lanes must match to advance the pair. Reinterpret as four `u32`
        // lanes: two all-ones `u64` lanes → all four `u32` lanes all-ones →
        // horizontal min non-zero; any mismatch → a zero lane → min 0.
        if vminvq_u32(vreinterpretq_u32_u64(eq)) == 0 {
            break;
        }
        end += 2;
    }
    end
}

#[cfg(test)]
mod prefix_tests {
    use super::{Cell, latin1_narrow_prefix, simple_cell_prefix};

    /// Scalar reference: the exact count of leading codepoints in [0x10, 0xFF].
    fn ref_prefix(cps: &[u32]) -> usize {
        cps.iter()
            .take_while(|&&c| (0x10..=0xFF).contains(&c))
            .count()
    }

    /// Scalar reference: the exact count of leading cells matching the mask/target.
    fn ref_cell_prefix(cells: &[Cell], mask: u64, target: u64) -> usize {
        cells
            .iter()
            .take_while(|c| c.cval() & mask == target)
            .count()
    }

    /// The prescan must never report a prefix longer than the true Latin-1 run,
    /// and every codepoint it reports must actually be in `[0x10, 0xFF]` — an
    /// out-of-range codepoint placed just before, on, and after each 4-lane
    /// (`u32`) vector edge is where a SIMD prescan could miscount. The caller's
    /// scalar loop then finds the exact boundary, so an undercount (e.g. the
    /// scalar-fallback 0) is still correct. Same shape as the stream layer's
    /// `apc_vector_boundaries_match_scalar` (8c523ed03).
    #[test]
    fn latin1_prefix_never_overcounts_at_vector_boundaries() {
        let out_of_range = [0x00u32, 0x0F, 0x100, 0x1F600, 0x4E16, 0x7F_FFFF];
        for position in 0..=20usize {
            for oor in out_of_range {
                let mut cps: Vec<u32> = std::iter::repeat_n(b'a' as u32, 24).collect();
                cps[position] = oor;
                let got = latin1_narrow_prefix(&cps);
                let want = ref_prefix(&cps);
                assert!(
                    got <= want,
                    "over-counted at position {position}, oor {oor:#x}: {got} > true {want}"
                );
                assert!(
                    cps[..got].iter().all(|&c| (0x10..=0xFF).contains(&c)),
                    "reported non-Latin-1 at position {position}, oor {oor:#x}: got {got}"
                );
            }
        }
    }

    /// Short inputs (below the vector width) and a leading out-of-range
    /// codepoint must not panic and must report 0-or-in-range.
    #[test]
    fn latin1_prefix_short_and_leading_oor() {
        for n in 0..4usize {
            let s: Vec<u32> = std::iter::repeat_n(0x62u32, n).collect();
            assert!(latin1_narrow_prefix(&s) <= n);
        }
        assert_eq!(latin1_narrow_prefix(&[0x100, 0x41, 0x42]), 0);
        assert_eq!(latin1_narrow_prefix(&[]), 0);
    }

    /// On the primary target the vector fast path must actually engage — an
    /// all-in-range slice a whole number of vectors long is skipped entirely
    /// (otherwise the "optimization" would silently no-op).
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    #[test]
    fn latin1_prefix_fast_path_engages_on_aarch64() {
        let all: Vec<u32> = std::iter::repeat_n(0x41u32, 16).collect();
        assert_eq!(latin1_narrow_prefix(&all), 16);
    }

    /// The cell prescan must never over-count past the first non-matching cell,
    /// and every cell it reports must actually match `cval() & mask == target`.
    /// A mismatching cell (wrong style, or a differing masked structural bit) is
    /// placed just before, on, and after each 2-lane (`u64`) vector edge — the
    /// offsets where a SIMD prescan could miscount. The caller's scalar loop
    /// finds the exact boundary, so an undercount is still correct.
    #[test]
    fn simple_cell_prefix_never_overcounts_at_vector_boundaries() {
        let mask = Cell::SIMPLE_MASK;
        let target = Cell::simple_check_expected(7);
        let matching = Cell::from_cval(target);
        // Two flavours of mismatch: a different style_id (still a simple cell),
        // and a differing masked structural bit (the hyperlink flag, bit 45).
        let other_style = Cell::from_cval(Cell::simple_check_expected(9));
        let structural = Cell::from_cval(target | (1 << 45));
        for mismatch in [other_style, structural] {
            for position in 0..=12usize {
                let mut cells: Vec<Cell> = std::iter::repeat_n(matching, 14).collect();
                cells[position] = mismatch;
                // SAFETY: `cells` is a live slice of `cells.len()` cells.
                let got = unsafe { simple_cell_prefix(cells.as_ptr(), cells.len(), mask, target) };
                let want = ref_cell_prefix(&cells, mask, target);
                assert!(got <= want, "over-counted at {position}: {got} > {want}");
                assert!(
                    cells[..got].iter().all(|c| c.cval() & mask == target),
                    "reported non-matching cell at {position}: got {got}"
                );
            }
        }
    }

    /// Short inputs (below the vector width) and a leading mismatch must not
    /// panic and must report 0-or-matching.
    #[test]
    fn simple_cell_prefix_short_and_leading_mismatch() {
        let mask = Cell::SIMPLE_MASK;
        let target = Cell::simple_check_expected(3);
        let m = Cell::from_cval(target);
        for n in 0..2usize {
            let s: Vec<Cell> = std::iter::repeat_n(m, n).collect();
            // SAFETY: `s` is a live slice of `n` cells.
            assert!(unsafe { simple_cell_prefix(s.as_ptr(), s.len(), mask, target) } <= n);
        }
        let lead: Vec<Cell> = vec![Cell::from_cval(Cell::simple_check_expected(1)), m, m];
        // SAFETY: `lead` is a live slice of 3 cells.
        assert_eq!(
            unsafe { simple_cell_prefix(lead.as_ptr(), lead.len(), mask, target) },
            0
        );
    }

    /// On the primary target the cell fast path must actually engage.
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    #[test]
    fn simple_cell_prefix_fast_path_engages_on_aarch64() {
        let mask = Cell::SIMPLE_MASK;
        let target = Cell::simple_check_expected(5);
        let all: Vec<Cell> = std::iter::repeat_n(Cell::from_cval(target), 8).collect();
        // SAFETY: `all` is a live slice of 8 cells.
        assert_eq!(
            unsafe { simple_cell_prefix(all.as_ptr(), all.len(), mask, target) },
            8
        );
    }
}
