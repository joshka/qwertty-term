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

    #[cold]
    fn log_no_prior_character(&self) {
        self.log.warn(
            "terminal",
            format_args!("zero-width character with no prior character, ignoring"),
        );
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
            self.log_no_prior_character();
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
                self.log_no_prior_character();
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

            // Not in 1.1.0, whose render state keeps showing the base alone. The
            // same fix is proposed upstream: ghostty-org/ghostty#15676.
            self.screen_mut().cursor_mark_dirty();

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
    pub(super) fn print_wrap(&mut self) {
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
