//! Resize-without-reflow, erase, reset, and clone (port of the corresponding
//! PageList methods). The reflow engine lives in `reflow.rs`.

use super::iter::{Chunk, Direction};
use super::pin::Pin;
use super::{IncreaseCapacity, MemoryPool, Node, NodeList, PageList, Viewport, min_max_size};
use crate::page::size::CellCountInt;
use crate::page::{Cell as PageCell, CloneFromError, Page, Wide};
use crate::point::{Point, Tag};

/// Resize options. Port of `PageList.Resize`.
#[derive(Debug, Clone, Copy)]
pub struct Resize {
    pub cols: Option<CellCountInt>,
    pub rows: Option<CellCountInt>,
    pub reflow: bool,
    pub cursor: Option<ResizeCursor>,
}

impl Default for Resize {
    fn default() -> Self {
        Resize {
            cols: None,
            rows: None,
            reflow: true,
            cursor: None,
        }
    }
}

/// Split failure. Port of `PageList.SplitError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    OutOfSpace,
    /// The pin is not in the list. Not upstream, which requires a valid pin.
    InvalidPin,
}

/// Cursor info for resize. Port of `Resize.Cursor`.
#[derive(Debug, Clone, Copy)]
pub struct ResizeCursor {
    pub x: CellCountInt,
    pub y: CellCountInt,
    /// Optional pre-existing tracked pin at the cursor. This must be a pin of the list.
    pub(crate) pin: Option<*mut Pin>,
}

impl ResizeCursor {
    pub fn new(x: CellCountInt, y: CellCountInt) -> Self {
        Self { x, y, pin: None }
    }
}

/// Portion of the old prompt to omit while reflowing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResizeBlank {
    /// The first row to blank. This has to be a pin that the list tracks, so
    /// that it still points at that row if the row count changes first.
    pub(crate) start: *const Pin,
    pub(crate) extent: BlankExtent,
}

/// Whether prompt clearing stops at the end of the row or the active area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlankExtent {
    Line,
    ToBottom,
}

impl PageList {
    /// Whether there is enough memory for a resize, which cannot stop halfway. Upstream's returns
    /// an error at that point, and can leave pages of different widths.
    pub(crate) fn has_memory_to_resize(&self, cols: CellCountInt, rows: CellCountInt) -> bool {
        use crate::page::size::MAX_PAGE_SIZE;
        // Copying links and graphemes in another order can take twice as much, and capacities
        // double when they grow. The rest is a margin for the cells.
        self.has_memory_within(
            cols,
            rows,
            MAX_PAGE_SIZE / 8,
            crate::compress::mem::is_available,
        )
    }

    pub(super) fn has_memory_within(
        &self,
        cols: CellCountInt,
        rows: CellCountInt,
        max_row_data: usize,
        is_available: impl FnOnce(usize) -> bool,
    ) -> bool {
        // A row must fit in one page. It can join wrapped rows, each from another page.
        let joined = usize::from(cols / self.cols.max(1)) + 2;
        let mut recent = std::collections::VecDeque::with_capacity(joined.min(64));
        let (mut row_data, mut largest) = (0usize, 0usize);
        let mut node = self.pages.first;
        while !node.is_null() {
            // SAFETY: the list owns its nodes. This reads no cells, which may be compressed.
            let page = unsafe { &(*node).data };
            let data = page.capacity.string_bytes as usize + page.capacity.grapheme_bytes as usize;
            if recent.len() == joined {
                row_data -= recent.pop_front().unwrap_or(0);
            }
            recent.push_back(data);
            row_data += data;
            if row_data > max_row_data {
                return false;
            }
            largest = largest.max(page.byte_len());
            node = unsafe { (*node).next };
        }

        // Wider rows take more memory even if they are mostly blank, up to the scrollback limit.
        let wider = usize::from(cols.saturating_sub(self.cols));
        let growth = (self.page_size / usize::from(self.cols.max(1))).saturating_mul(wider);
        let growth = growth.min(self.max_size().saturating_sub(self.page_size));
        let active = min_max_size(cols, rows);
        is_available(growth.saturating_add(active).saturating_add(2 * largest))
    }

    /// Resize the page list. Port of `resize`.
    pub fn resize(&mut self, opts: Resize) {
        self.resize_with_options(opts, true, None);
    }

    /// Resize with control over history pull-down and prompt redraw.
    pub(crate) fn resize_with_options(
        &mut self,
        opts: Resize,
        pull_scrollback: bool,
        blank: Option<ResizeBlank>,
    ) {
        // A resize keeps blank rows that have a tracked pin.
        self.free_released();
        self.compression.restart();
        self.invalidate_viewport_offset();
        if let Some(cols) = opts.cols.filter(|&cols| cols != self.cols) {
            self.min_max_lines = super::initial_capacity(cols).rows as usize;
        }

        if !opts.reflow {
            self.resize_without_reflow(opts, pull_scrollback);
            self.enforce_lines();
            self.assert_integrity();
            return;
        }

        self.min_max_size = min_max_size(
            opts.cols.unwrap_or(self.cols),
            opts.rows.unwrap_or(self.rows),
        );

        let cols = opts.cols.unwrap_or(self.cols);
        use std::cmp::Ordering;
        match cols.cmp(&self.cols) {
            Ordering::Equal => self.resize_without_reflow(opts, pull_scrollback),
            Ordering::Greater => {
                self.resize_cols(cols, opts.cursor, pull_scrollback, blank);
                self.resize_without_reflow(opts, pull_scrollback);
            }
            Ordering::Less => {
                let mut copy = opts;
                copy.cols = Some(self.cols);
                let old_top = self.total_rows - self.rows as usize;
                self.resize_without_reflow(copy, pull_scrollback);
                // Row resizing moves the active origin without moving the cursor's
                // screen row. Reflow needs its position relative to the new origin.
                let mut cursor = opts.cursor;
                if let Some(c) = &mut cursor {
                    let screen_y = old_top + c.y as usize;
                    let new_top = self.total_rows - self.rows as usize;
                    if screen_y >= new_top {
                        c.y = (screen_y - new_top) as CellCountInt;
                    }
                }
                self.resize_cols(cols, cursor, pull_scrollback, blank);
            }
        }

        if self.viewport == Viewport::Pin && self.pin_is_active(unsafe { *self.viewport_pin }) {
            self.viewport = Viewport::Active;
        }
        self.enforce_lines();
        self.assert_integrity();
    }

    /// Resize without reflow (row/col truncation or padding). Port of
    /// `resizeWithoutReflow`.
    fn resize_without_reflow(&mut self, opts: Resize, pull_scrollback: bool) {
        if !opts.reflow {
            self.min_max_size = min_max_size(
                opts.cols.unwrap_or(self.cols),
                opts.rows.unwrap_or(self.rows),
            );
        }

        if let Some(cols) = opts.cols {
            use std::cmp::Ordering;
            match cols.cmp(&self.cols) {
                Ordering::Equal => {}
                Ordering::Less => {
                    // Shrink cols: clear beyond-cols cells, set page cols, clamp pins.
                    let mut it =
                        self.page_iterator(Direction::RightDown, Point::screen(0, 0), None);
                    while let Some(chunk) = unsafe { it.next() } {
                        unsafe {
                            let rows = (*chunk.node).data.size.rows as usize;
                            for y in 0..rows {
                                let row = (*chunk.node).data.get_row(y);
                                // A truncated wide character must lose its head, too.
                                let page = &mut (*chunk.node).data;
                                let cells = page.get_cells(row);
                                let split = (*cells)[cols as usize - 1].wide() == Wide::Wide;
                                page.clear_cells(
                                    row,
                                    cols as usize - usize::from(split),
                                    page.size.cols as usize,
                                );
                            }
                            (*chunk.node).data.size.cols = cols;
                            (*chunk.node).data.assert_integrity();
                        }
                    }
                    for &p in &self.tracked_pins {
                        unsafe {
                            if (*p).x >= cols {
                                (*p).x = cols - 1;
                            }
                        }
                    }
                    self.cols = cols;
                }
                Ordering::Greater => {
                    let old_cols = self.cols;
                    let mut it =
                        self.page_iterator(Direction::RightDown, Point::screen(0, 0), None);
                    while let Some(chunk) = unsafe { it.next() } {
                        self.cols = old_cols;
                        self.resize_grow_cols(cols, chunk);
                    }
                    self.cols = cols;
                }
            }
        }

        if let Some(rows) = opts.rows {
            use std::cmp::Ordering;
            match rows.cmp(&self.rows) {
                Ordering::Equal => {}
                Ordering::Less => {
                    let trimmed = self.trim_trailing_blank_rows(self.rows - rows);
                    self.total_rows -= trimmed as usize;
                    self.rows = rows;
                }
                Ordering::Greater => {
                    // `rows` is set before growing, so that `grow` doesn't prune
                    // pages that the active area needs. Until the last `grow`,
                    // the list has fewer rows than that. The caller checks the
                    // result.
                    #[cfg(feature = "slow_runtime_safety")]
                    {
                        self.integrity_checks_paused = true;
                    }
                    self.resize_more_rows(rows, opts.cursor, pull_scrollback);
                    #[cfg(feature = "slow_runtime_safety")]
                    {
                        self.integrity_checks_paused = false;
                    }
                }
            }
        }
    }

    /// Make the active area taller, pulling rows down from the scrollback if
    /// that is wanted.
    fn resize_more_rows(
        &mut self,
        rows: CellCountInt,
        cursor: Option<ResizeCursor>,
        pull_scrollback: bool,
    ) {
        if !pull_scrollback || cursor.is_some_and(|cursor| cursor.y < self.rows - 1) {
            let delta = rows - self.rows;
            self.rows = rows;
            for _ in 0..delta {
                self.grow();
            }
            return;
        }
        self.rows = rows;
        let mut count = 0usize;
        let mut node = self.pages.first;
        let mut enough = false;
        while !node.is_null() {
            count += unsafe { (*node).data.size.rows } as usize;
            if count >= rows as usize {
                enough = true;
                break;
            }
            node = unsafe { (*node).next };
        }
        if !enough {
            for _ in count..rows as usize {
                self.grow();
            }
        }
        if self.viewport == Viewport::Pin && self.pin_is_active(unsafe { *self.viewport_pin }) {
            self.viewport = Viewport::Active;
        }
    }

    /// Grow columns without reflow for a single page chunk. Port of
    /// `resizeWithoutReflowGrowCols`.
    fn resize_grow_cols(&mut self, cols: CellCountInt, chunk: Chunk) {
        debug_assert!(cols > self.cols);
        let node = chunk.node;
        self.cols = cols;

        unsafe {
            // Fast path: capacity in the page (unless a stale spacer_head at old last col).
            if (*node).data.capacity.cols >= cols {
                let old_cols = (*node).data.size.cols;
                let mut fast = true;
                for y in 0..(*node).data.size.rows as usize {
                    let row = (*node).data.get_row(y);
                    let cells = (*node).data.get_cells(row);
                    if (*cells)[old_cols as usize - 1].wide() == crate::page::Wide::SpacerHead {
                        fast = false;
                        break;
                    }
                }
                if fast {
                    (*node).data.size.cols = cols;
                    return;
                }
            }
        }

        // Slow path: allocate wider page(s) and copy rows.
        let mut cap = match (unsafe { &(*node).data }).capacity.adjust_cols(cols) {
            Ok(c) => c.limit_rows(),
            Err(_) => {
                let mut cap = unsafe { (*node).data.capacity };
                cap.cols = cols;
                cap.rows = unsafe { (*node).data.size.rows }.min(cap.rows);
                cap.limit_rows()
            }
        };

        let prev = unsafe { (*node).prev };
        let mut copied: CellCountInt = 0;

        // A failed backfill still owns its successful prefix. Remap those pins
        // now, before the source node is destroyed (PageList.zig:3370).
        unsafe {
            if !prev.is_null() {
                let prev_start = (*prev).data.size.rows;
                let _ = append_rows(&mut (*prev).data, &(*node).data, &mut copied);
                for &p in &self.tracked_pins {
                    if (*p).node == node && (*p).y < copied {
                        (*p).node = prev;
                        (*p).y += prev_start;
                    }
                }
            }

            while copied < (*node).data.size.rows {
                let new_node = self.create_page(cap);
                let y_start = copied;
                let result = append_rows(&mut (*new_node).data, &(*node).data, &mut copied);
                let y_end = copied;
                if y_start == y_end {
                    // Bitmap allocations cannot cross a word boundary. Copying
                    // in cell order can need more space than the original order.
                    self.destroy_node(new_node);
                    let err = result.expect_err("empty resize page must fit at least one row");
                    let dim = IncreaseCapacity::for_clone_error(err)
                        .expect("a new page cannot require a rehash");
                    cap = Self::grown_capacity(&(*node).data, cap, dim)
                        .expect("resized row exceeds maximum page size");
                    continue;
                }
                self.pages.insert_before(node, new_node);
                for &p in &self.tracked_pins {
                    if (*p).node != node || (*p).y < y_start || (*p).y >= y_end {
                        continue;
                    }
                    (*p).node = new_node;
                    (*p).y -= y_start;
                }
            }
            debug_assert_eq!(copied, (*node).data.size.rows);

            self.pages.remove(node);
            self.destroy_node(node);
        }
    }

    /// Count trailing blank rows up to `max`. Port of `trailingBlankLines`.
    #[allow(dead_code)]
    pub(crate) fn trailing_blank_lines(&self, max: CellCountInt) -> CellCountInt {
        let mut count = 0;
        let mut node = self.pages.last;
        while !node.is_null() {
            unsafe {
                let len = (*node).data.size.rows as usize;
                for i in 0..len {
                    let rev_i = len - i - 1;
                    let row = (*node).data.get_row(rev_i);
                    if !(*row).blank() && PageCell::has_text_any(&*(*node).data.get_cells(row)) {
                        return count;
                    }
                    count += 1;
                    if count >= max {
                        return count;
                    }
                }
                node = (*node).prev;
            }
        }
        count
    }

    /// Trim up to `max` trailing blank rows (respecting pins). Returns the number
    /// trimmed. Port of `trimTrailingBlankRows`.
    pub(crate) fn trim_trailing_blank_rows(&mut self, max: CellCountInt) -> CellCountInt {
        let mut trimmed = 0;
        let mut invalidated = std::ptr::null_mut();
        let bl = self.get_bottom_right(Tag::Screen).unwrap();
        let mut it = unsafe { bl.row_iterator(Direction::LeftUp, None) };
        while let Some(row_pin) = unsafe { it.next() } {
            unsafe {
                let page = &(*row_pin.node).data;
                let row = page.get_row(row_pin.y as usize);
                if !(*row).blank() && PageCell::has_text_any(&*page.get_cells(row)) {
                    return trimmed;
                }
                let mut has_pin = false;
                for &p in &self.tracked_pins {
                    if (*p).node == row_pin.node && (*p).y == row_pin.y {
                        has_pin = true;
                        break;
                    }
                }
                if has_pin {
                    return trimmed;
                }
                if invalidated != row_pin.node && (*row_pin.node).data.size.rows > 1 {
                    self.invalidate_node_layout(row_pin.node);
                    invalidated = row_pin.node;
                }
                let page = &mut (*row_pin.node).data;
                page.reset_row(page.get_row(row_pin.y as usize));
                page.size.rows -= 1;
                if (*row_pin.node).data.size.rows == 0 {
                    self.erase_page(row_pin.node);
                } else {
                    (*row_pin.node).data.assert_integrity();
                }
                trimmed += 1;
                if trimmed >= max {
                    return trimmed;
                }
            }
        }
        trimmed
    }

    // ---- reset ----

    /// Reset to an empty state, preserving tracked-pin pointer stability. Port of
    /// `reset`.
    pub fn reset(&mut self) {
        self.compression.reset();
        self.page_serial_epoch = self.page_serial;
        self.grow_hints = [None; 3];

        // Free all existing pages.
        let mut it = self.pages.first;
        while !it.is_null() {
            let next = unsafe { (*it).next };
            unsafe { self.destroy_node(it) };
            it = next;
        }
        self.pages = NodeList::empty();
        self.page_size = 0;

        // Keep just enough mappings for the new active area (PageList.reset).
        let count = usize::from(self.rows.div_ceil(super::initial_capacity(self.cols).rows));
        self.pool.free_nodes.truncate(count);
        self.pool
            .reserved
            .truncate(count - self.pool.free_nodes.len());
        let (pages, page_size) =
            super::init_pages(&mut self.pool, &mut self.page_serial, self.cols, self.rows);
        self.pages = pages;
        self.page_size = page_size;
        self.total_rows = self.rows as usize;

        // Move all tracked pins to the first page, mark garbage.
        let first = self.pages.first;
        for &p in &self.tracked_pins {
            unsafe {
                (*p).node = first;
                (*p).x = 0;
                (*p).y = 0;
                (*p).garbage = true;
            }
        }
        unsafe { (*self.viewport_pin).garbage = false };
        self.viewport = Viewport::Active;
        self.assert_integrity();
    }

    // ---- erase ----

    /// Erase all history rows, optionally up to a bottom bound. Port of `eraseHistory`.
    pub fn erase_history(&mut self, bl_pt: Option<Point>) {
        self.erase_rows(Point::history(0, 0), bl_pt);
    }

    /// Erase active rows from the top to `y` inclusive. Port of `eraseActive`.
    pub fn erase_active(&mut self, y: CellCountInt) {
        debug_assert!(y < self.rows);
        self.erase_rows(Point::active(0, 0), Some(Point::active(0, y as u32)));
    }

    /// Physically erase rows in `[tl, bl]`. Port of `eraseRows`.
    fn erase_rows(&mut self, tl_pt: Point, bl_pt: Option<Point>) {
        self.compression.mark();
        let mut erased = 0usize;
        let mut it = self.page_iterator(Direction::RightDown, tl_pt, bl_pt);
        while let Some(chunk) = unsafe { it.next() } {
            unsafe {
                if chunk.full_page() {
                    // Special case: erasing the only page.
                    if (*chunk.node).next.is_null() && (*chunk.node).prev.is_null() {
                        erased += (*chunk.node).data.size.rows as usize;
                        self.invalidate_node_layout(chunk.node);
                        (*chunk.node).data.reinit();
                        (*chunk.node).data.size.rows = 0;
                        // Reinitializing restores the capacity's width.
                        (*chunk.node).data.size.cols = self.cols;
                        break;
                    }
                    erased += (*chunk.node).data.size.rows as usize;
                    if tl_pt.tag == Tag::History {
                        for &p in &self.tracked_pins {
                            if (*p).node == chunk.node {
                                (*p).garbage = true;
                            }
                        }
                    }
                    self.erase_page(chunk.node);
                    continue;
                }

                self.invalidate_node_layout(chunk.node);
                debug_assert_eq!(chunk.start, 0);
                let scroll_amount = (*chunk.node).data.size.rows - chunk.end;
                for i in 0..scroll_amount as usize {
                    let src = (*chunk.node).data.get_row(i + chunk.end as usize);
                    let dst = (*chunk.node).data.get_row(i);
                    std::ptr::swap(dst, src);
                    (*dst).set_dirty(true);
                }
                for i in scroll_amount as usize..(*chunk.node).data.size.rows as usize {
                    let row = (*chunk.node).data.get_row(i);
                    (*chunk.node).data.reset_row(row);
                }
                for &p in &self.tracked_pins {
                    if (*p).node != chunk.node {
                        continue;
                    }
                    if (*p).y >= chunk.end {
                        (*p).y -= chunk.end;
                    } else {
                        (*p).y = 0;
                        (*p).x = 0;
                        if tl_pt.tag == Tag::History {
                            (*p).garbage = true;
                        }
                    }
                }
                (*chunk.node).data.size.rows = scroll_amount;
                erased += chunk.end as usize;
                (*chunk.node).data.assert_integrity();
            }
        }

        self.total_rows -= erased;

        if tl_pt.tag == Tag::Active {
            for _ in 0..erased {
                self.grow();
            }
        }
        self.fixup_viewport(erased);
        self.assert_integrity();
    }

    /// Erase a single page (front/back only). Port of `erasePage`.
    pub(crate) fn erase_page(&mut self, node: *mut Node) {
        unsafe {
            debug_assert!(!(*node).next.is_null() || !(*node).prev.is_null());
            debug_assert!((*node).prev.is_null() || (*node).next.is_null());

            for &p in &self.tracked_pins {
                if (*p).node != node {
                    continue;
                }
                let target = if !(*node).prev.is_null() {
                    (*node).prev
                } else {
                    (*node).next
                };
                (*p).node = target;
                (*p).y = 0;
                (*p).x = 0;
            }

            self.pages.remove(node);
            self.destroy_node(node);
        }
    }

    /// Copy the successor's first row over the row rotated to the bottom.
    /// Growing or splitting the destination leaves it adjacent to the source.
    ///
    /// # Safety
    /// Both nodes must be live, adjacent, and nonempty.
    unsafe fn copy_next_row(&mut self, mut node: *mut Node, next: *mut Node) {
        unsafe {
            let src = &(*next).data;
            let src_row = src.get_row(0);
            loop {
                let page = &mut (*node).data;
                let row = page.get_row(page.size.rows as usize - 1);
                let Err(err) = page.clone_row_from(src, row, src_row) else {
                    return;
                };
                if let Ok(grown) =
                    self.increase_capacity(node, IncreaseCapacity::for_clone_error(err))
                {
                    node = grown;
                    continue;
                }
                let mid = (*node).data.size.rows / 2;
                if mid != 0 && self.split(Pin::with(node, mid, 0)).is_ok() {
                    node = (*node).next;
                    continue;
                }
                // A single row at maximum capacity can still preserve text.
                let page = &mut (*node).data;
                page.clone_partial_row_from_lossy(src, row, src_row, 0, page.size.cols as usize);
                return;
            }
        }
    }

    /// Fast-path erase of exactly one row, shifting following rows up. Port of `eraseRow`.
    pub fn erase_row(&mut self, pt: Point) {
        self.compression.mark();
        let pn = self.pin(pt).unwrap();
        let mut node = pn.node;
        unsafe {
            self.invalidate_node_layout(node);
            rotate_once_rows(
                &mut (*node).data,
                pn.y as usize,
                (*node).data.size.rows as usize,
            );

            for &p in &self.tracked_pins {
                if (*p).node == node && (*p).y > pn.y {
                    (*p).y -= 1;
                }
            }
            self.fixup_viewport(1);
            (*node).data.dirty = true;

            while !(*node).next.is_null() {
                let next = (*node).next;
                self.copy_next_row(node, next);
                node = next;
                self.invalidate_node_layout(node);
                rotate_once_rows(&mut (*node).data, 0, (*node).data.size.rows as usize);
                (*node).data.dirty = true;

                for &p in &self.tracked_pins {
                    if (*p).node != node {
                        continue;
                    }
                    if (*p).y == 0 {
                        (*p).node = (*node).prev;
                        (*p).y = (*(*node).prev).data.size.rows - 1;
                    } else {
                        (*p).y -= 1;
                    }
                }
            }

            let last_row = (*node).data.get_row((*node).data.size.rows as usize - 1);
            (*node).data.reset_row(last_row);
        }
        self.assert_integrity();
    }

    /// Erase one row, shifting only `limit` following rows up (leaving a blank).
    /// Port of `eraseRowBounded`.
    pub fn erase_row_bounded(&mut self, pt: Point, limit: usize) {
        self.compression.mark();
        let pn = self.pin(pt).unwrap();
        let mut node = pn.node;
        unsafe {
            // In-page bounded shift.
            if (*node).data.size.rows as usize - pn.y as usize > limit {
                self.invalidate_node_layout(node);
                let row = (*node).data.get_row(pn.y as usize);
                (*node).data.reset_row(row);
                rotate_once_rows(&mut (*node).data, pn.y as usize, pn.y as usize + limit + 1);
                (*node).data.dirty = true;

                if self.viewport == Viewport::Pin {
                    let p = self.viewport_pin;
                    if let Some(v) = self.viewport_offset_cache().as_mut() {
                        let ok = (*p).node == node
                            && (*p).y >= pn.y
                            && (*p).y <= pn.y + limit as CellCountInt
                            && (*p).y != 0;
                        if ok {
                            *v -= 1;
                        }
                    }
                }

                for &p in &self.tracked_pins {
                    if (*p).node == node && (*p).y >= pn.y && (*p).y <= pn.y + limit as CellCountInt
                    {
                        if (*p).y == 0 {
                            (*p).x = 0;
                        } else {
                            (*p).y -= 1;
                        }
                    }
                }
                self.assert_integrity();
                return;
            }

            self.invalidate_node_layout(node);
            rotate_once_rows(
                &mut (*node).data,
                pn.y as usize,
                (*node).data.size.rows as usize,
            );
            (*node).data.dirty = true;
            let mut shifted = (*node).data.size.rows as usize - pn.y as usize;

            if self.viewport == Viewport::Pin {
                let p = self.viewport_pin;
                if let Some(v) = self.viewport_offset_cache().as_mut()
                    && (*p).node == node
                    && (*p).y >= pn.y
                    && (*p).y != 0
                {
                    *v -= 1;
                }
            }
            for &p in &self.tracked_pins {
                if (*p).node == node && (*p).y >= pn.y {
                    if (*p).y == 0 {
                        (*p).x = 0;
                    } else {
                        (*p).y -= 1;
                    }
                }
            }

            while !(*node).next.is_null() {
                let next = (*node).next;
                self.copy_next_row(node, next);
                node = next;
                self.invalidate_node_layout(node);

                let shifted_limit = limit - shifted;
                if (*node).data.size.rows as usize > shifted_limit {
                    let row0 = (*node).data.get_row(0);
                    (*node).data.reset_row(row0);
                    rotate_once_rows(&mut (*node).data, 0, shifted_limit + 1);
                    (*node).data.dirty = true;

                    if self.viewport == Viewport::Pin {
                        let p = self.viewport_pin;
                        if let Some(v) = self.viewport_offset_cache().as_mut()
                            && (*p).node == node
                            && (*p).y as usize <= shifted_limit
                        {
                            *v -= 1;
                        }
                    }
                    for &p in &self.tracked_pins {
                        if (*p).node != node || (*p).y as usize > shifted_limit {
                            continue;
                        }
                        if (*p).y == 0 {
                            (*p).node = (*node).prev;
                            (*p).y = (*(*node).prev).data.size.rows - 1;
                        } else {
                            (*p).y -= 1;
                        }
                    }
                    self.assert_integrity();
                    return;
                }

                rotate_once_rows(&mut (*node).data, 0, (*node).data.size.rows as usize);
                (*node).data.dirty = true;
                shifted += (*node).data.size.rows as usize;

                if self.viewport == Viewport::Pin {
                    let p = self.viewport_pin;
                    if let Some(v) = self.viewport_offset_cache().as_mut()
                        && (*p).node == node
                    {
                        *v -= 1;
                    }
                }
                for &p in &self.tracked_pins {
                    if (*p).node != node {
                        continue;
                    }
                    if (*p).y == 0 {
                        (*p).node = (*node).prev;
                        (*p).y = (*(*node).prev).data.size.rows - 1;
                    } else {
                        (*p).y -= 1;
                    }
                }
            }

            let last_row = (*node).data.get_row((*node).data.size.rows as usize - 1);
            (*node).data.reset_row(last_row);
        }
        self.assert_integrity();
    }

    // ---- split / compact ----

    /// Split `p.node` at `p`: rows at and after `p.y` move to a new page. Port of
    /// `split`. Returns Err(OutOfSpace) if the page is a single row.
    pub fn split(&mut self, p: Pin) -> Result<(), SplitError> {
        let p = self.find_pin(p).ok_or(SplitError::InvalidPin)?;
        let original_node = p.node;
        unsafe {
            if (*original_node).data.size.rows <= 1 {
                return Err(SplitError::OutOfSpace);
            }
            if p.y == 0 {
                return Ok(());
            }

            let cap = (*original_node).data.capacity;
            let target = self.create_page(cap);
            let y_start = p.y;
            let y_end = (*original_node).data.size.rows;
            (*target).data.size.rows = y_end - y_start;
            (*target).data.size.cols = (*original_node).data.size.cols;
            if (*target)
                .data
                .clone_from(&(*original_node).data, y_start as usize, y_end as usize)
                .is_err()
            {
                self.destroy_node(target);
                return Err(SplitError::OutOfSpace);
            }

            self.invalidate_node_layout(original_node);
            self.compression.mark();
            for &tracked in &self.tracked_pins {
                if (*tracked).node != original_node || (*tracked).y < p.y {
                    continue;
                }
                (*tracked).node = target;
                (*tracked).y -= p.y;
            }

            for y in y_start..y_end {
                let row = (*original_node).data.get_row(y as usize);
                (*original_node).data.reset_row(row);
            }
            (*target).data.dirty = (*original_node).data.dirty;
            (*original_node).data.size.rows -= y_end - y_start;
            self.pages.insert_after(original_node, target);
        }
        self.assert_integrity();
        Ok(())
    }

    /// Compact a page to its minimum required capacity. Returns the new node, or None
    #[allow(dead_code)]
    /// if no compaction occurred. Port of `compact`. Internal (operates on a raw node
    /// handle vended by this list; `Screen` and tests are in-crate).
    pub(crate) fn compact(&mut self, node: *mut Node) -> Option<*mut Node> {
        unsafe {
            debug_assert!((*node).data.size.rows > 0);
            let req_cap = (*node)
                .data
                .exact_row_capacity(0, (*node).data.size.rows as usize);
            let new_size = crate::page::layout_total_size(req_cap);
            let old_size = (*node).data.byte_len();
            if new_size >= old_size {
                return None;
            }

            // Compaction alone requests exact backing instead of a pool item.
            let new_node = Box::into_raw(Node::new(Page::init(req_cap), self.page_serial));
            self.page_serial += 1;
            self.page_size += new_size;
            (*new_node).data.size = (*node).data.size;
            (*new_node).data.dirty = (*node).data.dirty;
            if (*new_node)
                .data
                .clone_from(&(*node).data, 0, (*node).data.size.rows as usize)
                .is_err()
            {
                self.destroy_node(new_node);
                return None;
            }

            for &p in &self.tracked_pins {
                if (*p).node == node {
                    (*p).node = new_node;
                }
            }

            self.pages.insert_before(node, new_node);
            self.pages.remove(node);
            self.destroy_node(node);
            self.compression.mark();
            (*new_node).data.assert_integrity();
            self.assert_integrity();
            Some(new_node)
        }
    }

    // ---- clone ----

    /// Clone the page list from `top` to `bot` inclusive. Port of `clone`. The
    /// returned clone's viewport is active. If `remap` is given, tracked pins in the
    /// range are duplicated into the clone and their old→new mapping recorded.
    pub fn clone(
        &self,
        top: Point,
        bot: Option<Point>,
        mut remap: Option<&mut Vec<(*mut Pin, *mut Pin)>>,
    ) -> PageList {
        let mut chunks = self.page_iterator(Direction::RightDown, top, bot);
        let mut count = 0;
        // SAFETY: the source list stays borrowed throughout the clone.
        while unsafe { chunks.next() }.is_some() {
            count += 1;
        }
        let mut pool = MemoryPool::init(count);
        let viewport_pin = pool.create_pin(Pin::default());
        let mut tracked_pins: Vec<*mut Pin> = vec![viewport_pin];

        let mut page_list = NodeList::empty();
        let mut page_serial: u64 = 0;
        let mut total_rows = 0usize;
        let mut page_size = 0usize;

        let mut it = self.page_iterator(Direction::RightDown, top, bot);
        while let Some(chunk) = unsafe { it.next() } {
            unsafe {
                let src_page = &(*chunk.node).data;
                // The source may have allocated strings or graphemes in a
                // different order. A row-order copy can fragment bitmap words.
                let mut cap = src_page.capacity;
                let node = loop {
                    let node = pool.allocate_node(cap, page_serial);
                    let page = &mut (*node).data;
                    page.size.rows = chunk.end - chunk.start;
                    page.size.cols = src_page.size.cols;
                    match page.clone_from(src_page, chunk.start as usize, chunk.end as usize) {
                        Ok(()) => {
                            page.dirty = src_page.dirty;
                            page.assert_integrity();
                            break node;
                        }
                        Err(err) => {
                            pool.destroy_node(node);
                            let dim = IncreaseCapacity::for_clone_error(err)
                                .expect("a fresh page cannot require a rehash");
                            cap = Self::grown_capacity(src_page, cap, dim)
                                .expect("cloned page exceeds the maximum page size");
                        }
                    }
                };
                let byte_len = (*node).data.byte_len();
                page_serial += 1;
                page_list.append(node);
                total_rows += (*node).data.size.rows as usize;
                page_size += byte_len;

                if let Some(remap) = remap.as_deref_mut() {
                    for &p in &self.tracked_pins {
                        if (*p).node != chunk.node || (*p).y < chunk.start || (*p).y >= chunk.end {
                            continue;
                        }
                        let mut new_p = *p;
                        new_p.node = node;
                        new_p.y -= chunk.start;
                        let new_ptr = pool.create_pin(new_p);
                        remap.push((p, new_ptr));
                        tracked_pins.push(new_ptr);
                    }
                }
            }
        }

        unsafe { *viewport_pin = Pin::at(page_list.first) };

        let mut result = PageList {
            compression: Default::default(),
            id: super::next_list_id(),
            pool,
            pages: page_list,
            page_serial,
            page_serial_epoch: 0,
            grow_hints: [None; 3],
            page_size,
            explicit_max_size: self.explicit_max_size,
            explicit_max_lines: self.explicit_max_lines,
            min_max_lines: self.min_max_lines,
            min_max_size: self.min_max_size,
            total_rows,
            tracked_pins,
            released: Default::default(),
            viewport: Viewport::Active,
            viewport_pin,
            viewport_pin_row_offset: None,
            #[cfg(feature = "slow_runtime_safety")]
            integrity_checks_paused: false,
            cols: self.cols,
            rows: self.rows,
        };

        if total_rows < self.rows as usize {
            let len = self.rows as usize - total_rows;
            for _ in 0..len {
                result.grow();
                unsafe {
                    let last = result.pages.last;
                    let row = (*last).data.get_row((*last).data.size.rows as usize - 1);
                    (*last)
                        .data
                        .clear_cells(row, 0, (*last).data.size.cols as usize);
                }
            }
            result.total_rows = result.rows as usize;
        }

        result.enforce_lines();
        result.assert_integrity();
        result
    }
}

/// Copy as many rows as fit, leaving failed copies in the default state.
/// The cursor advances only for rows that the destination retained.
fn append_rows(
    dst: &mut Page,
    src: &Page,
    copied: &mut CellCountInt,
) -> Result<(), CloneFromError> {
    if dst.size.rows == dst.capacity.rows {
        return Ok(());
    }
    dst.pause_integrity_checks(true);
    let mut result = Ok(());
    while dst.size.rows < dst.capacity.rows && *copied < src.size.rows {
        let y = dst.size.rows as usize;
        dst.size.rows += 1;
        let row = dst.get_row(y);
        // SAFETY: the two live pages are distinct, and both rows are in bounds.
        unsafe {
            if let Err(err) = dst.clone_row_from(src, row, src.get_row(*copied as usize)) {
                dst.reset_row(row);
                dst.size.rows -= 1;
                result = Err(err);
                break;
            }
        }
        *copied += 1;
    }
    dst.pause_integrity_checks(false);
    // A rejected first row leaves a detached, empty page that will be
    // discarded. Only retained pages have a positive row count.
    if dst.size.rows != 0 {
        dst.assert_integrity();
    }
    result
}

/// Rotate the row slice `[start, end)` left by one (Zig `fastmem.rotateOnce`):
/// `[a b c d] -> [b c d a]`. Moves each following row up by one, wrapping the
/// first to the end. Operates on the raw Row structs (cell offsets, not contents).
///
/// # Safety
/// `page` valid; `start <= end <= size.rows`.
unsafe fn rotate_once_rows(page: &mut crate::page::Page, start: usize, end: usize) {
    if end <= start + 1 {
        return;
    }
    unsafe {
        let first = *page.get_row(start);
        for i in start..end - 1 {
            let src = *page.get_row(i + 1);
            *page.get_row(i) = src;
        }
        *page.get_row(end - 1) = first;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{HyperlinkInsertId, SemanticPrompt};
    use crate::pagelist::Scroll;

    fn widen(list: &mut PageList, cols: u16) {
        list.resize(Resize {
            cols: Some(cols),
            reflow: false,
            ..Resize::default()
        });
    }

    #[test]
    fn shrink_without_scrollback_discards_placement_pin() {
        let mut list = PageList::init(10, 6, Some(0));
        let placement = list.track_pin(list.active_top_left());
        let cursor = list.track_pin(list.pin(Point::active(8, 5)).unwrap());
        list.resize(Resize {
            cols: Some(17),
            rows: Some(4),
            reflow: true,
            cursor: Some(ResizeCursor {
                x: 8,
                y: 5,
                pin: Some(cursor),
            }),
        });
        list.erase_history(None);
        unsafe {
            assert!((*placement).garbage);
            assert!(!(*cursor).garbage);
            assert_eq!(
                list.point_from_pin(Tag::Active, *cursor),
                Some(Point::active(8, 3))
            );
        }
        list.untrack_pin(placement);
        list.untrack_pin(cursor);
    }

    #[test]
    fn erase_history_discards_only_erased_pins() {
        for split in [false, true] {
            let mut s = PageList::init(80, 24, None);
            s.grow_rows(10);
            if split {
                s.split(s.pin(Point::screen(0, 8)).unwrap()).unwrap();
            }
            let history = s.track_pin(s.pin(Point::history(0, 5)).unwrap());
            let active = s.track_pin(s.pin(Point::active(0, 2)).unwrap());
            s.erase_history(None);
            assert_eq!(s.total_rows(), 24);
            unsafe {
                assert!((*history).garbage);
                assert_eq!((*history).node, s.first_node());
                assert_eq!(((*history).x, (*history).y), (0, 0));
                assert!(!(*active).garbage);
                assert_eq!(
                    s.point_from_pin(Tag::Screen, *active),
                    Some(Point::screen(0, 2))
                );
            }
            s.untrack_pin(history);
            s.untrack_pin(active);
        }
    }

    #[test]
    fn clone_retries_fragmented_hyperlink_strings() {
        let mut list = PageList::init(80, 4, None);
        // Each 30 + 34 pair fills a bitmap word. Cloning in row order
        // groups the two 30s, leaving too little space for the last 34.
        unsafe {
            let node = list
                .increase_capacity(list.first_node(), Some(IncreaseCapacity::StringBytes))
                .unwrap();
            let node = list
                .increase_capacity(node, Some(IncreaseCapacity::HyperlinkBytes))
                .unwrap();
            let page = &mut (*node).data;
            for (y, chunks) in [(0, 30), (2, 34), (1, 30), (3, 34)] {
                let uri = vec![b'a' + y as u8; chunks * 32];
                let id = page
                    .insert_hyperlink(&uri, HyperlinkInsertId::Implicit(y as u32))
                    .unwrap();
                let (row, cell) = page.get_row_and_cell(0, y);
                *cell = PageCell::init(65);
                page.set_hyperlink(row, cell, id).unwrap();
            }
            assert_eq!(page.capacity.string_bytes, 4096);
            let copy = list.clone(Point::screen(0, 0), None, None);
            let result = &(*copy.first_node()).data;
            assert!(result.capacity.string_bytes > page.capacity.string_bytes);
            for y in 0..4 {
                assert_eq!(
                    result.hyperlink_key(result.get_row_and_cell(0, y).1),
                    page.hyperlink_key(page.get_row_and_cell(0, y).1)
                );
            }
        }
    }

    #[test]
    fn erasing_the_only_page_keeps_the_width() {
        let mut s = PageList::init(80, 5, Some(0));
        s.resize(Resize {
            cols: Some(40),
            reflow: false,
            ..Default::default()
        });
        s.erase_active(4);
        assert_eq!(unsafe { (*s.first_node()).data.size.cols }, 40);
    }

    #[test]
    fn column_shrink_clears_split_wide_character() {
        let mut s = PageList::init(4, 2, None);
        unsafe {
            let page = &mut (*s.first_node()).data;
            let (row, head) = page.get_row_and_cell(2, 0);
            (*row).mark_written();
            *head = PageCell::init('中' as u32);
            (*head).set_wide(Wide::Wide);
            (*head.add(1)).set_wide(Wide::SpacerTail);
        }
        s.resize(Resize {
            cols: Some(3),
            reflow: false,
            ..Default::default()
        });
        assert!(
            s.get_cell(Point::active(2, 0))
                .unwrap()
                .page_cell()
                .is_zero()
        );
    }

    #[test]
    fn resize_remaps_pins_even_when_backfill_stops_early() {
        for partial in [false, true] {
            let mut s = PageList::init(8, 10, None);
            s.grow_rows(3);
            s.split(s.pin(Point::screen(0, 1)).unwrap()).unwrap();
            let mut second = s.last_node();
            unsafe {
                if partial {
                    while (*second).data.capacity.grapheme_bytes < 2048 {
                        second = s
                            .increase_capacity(second, Some(IncreaseCapacity::GraphemeBytes))
                            .unwrap();
                    }
                    // The first destination has space for row 0 and only
                    // part of row 1. The latter must be completely undone.
                    for x in 0..8 {
                        write_graphemes(&mut (*second).data, x, 1, 64);
                    }
                }
                let (row, cell) = (*second).data.get_row_and_cell(0, 0);
                (*row).mark_written();
                *cell = PageCell::init('X' as u32);
            }
            let tracked = s.track_pin(Pin::at(second));
            s.scroll(Scroll::Pin(Pin::at(second)));
            let offset = s.scrollbar().offset;
            widen(&mut s, 9);
            assert_eq!(s.viewport_state(), Viewport::Pin);
            assert_eq!(s.scrollbar().offset, offset);
            unsafe {
                assert_eq!((*tracked).node, s.first_node());
                assert_eq!((*s.viewport_pin).node, s.first_node());
                assert_eq!((*tracked).y, 1);
                assert_eq!((*(*tracked).row_and_cell().1).codepoint(), 'X' as u32);
                if partial {
                    assert_eq!((*s.first_node()).data.size.rows, 2);
                    assert_eq!((*s.first_node()).data.grapheme_count(), 0);
                    assert_eq!((*s.last_node()).data.grapheme_count(), 8);
                }
            }
            s.untrack_pin(tracked);
        }
    }

    fn write_graphemes(page: &mut Page, x: usize, y: usize, len: usize) {
        let (row, cell) = page.get_row_and_cell(x, y);
        unsafe {
            (*row).mark_written();
            *cell = PageCell::init('a' as u32);
            page.set_graphemes(row, cell, &[0x301; 64][..len]).unwrap();
        }
    }

    // Two bitmap words fit exactly when the four 16-chunk cells precede
    // the four 13-chunk cells and one 12-chunk cell, but not in cell order.
    fn fragmented_page(later_row: bool) -> PageList {
        let mut s = PageList::init(10, 2, Some(0));
        unsafe {
            let mut node = s.first_node();
            while (*node).data.capacity.grapheme_bytes < 2048 {
                node = s
                    .increase_capacity(node, Some(IncreaseCapacity::GraphemeBytes))
                    .unwrap();
            }
            let page = &mut (*node).data;
            assert_eq!(page.capacity.grapheme_bytes, 2048);
            for x in [1, 3, 5, 7, 0, 2, 4, 6] {
                write_graphemes(
                    page,
                    x,
                    usize::from(later_row),
                    if x % 2 == 0 { 52 } else { 64 },
                );
            }
            write_graphemes(page, if later_row { 0 } else { 8 }, 0, 48);
        }
        s
    }

    fn check_graphemes(s: &PageList, later_row: bool) {
        assert_eq!(s.total_rows(), 2);
        let mut node = s.first_node();
        let mut count = 0;
        unsafe {
            while !node.is_null() {
                count += (*node).data.grapheme_count();
                node = (*node).next;
            }
            assert_eq!(count, 9);
            for i in 0..9 {
                let (x, y, n) = if i == 8 {
                    (if later_row { 0 } else { 8 }, 0, 48)
                } else {
                    (i, u32::from(later_row), if i % 2 == 0 { 52 } else { 64 })
                };
                let pin = s.pin(Point::active(x, y)).unwrap();
                let cps = (*pin.node)
                    .data
                    .lookup_grapheme(pin.row_and_cell().1)
                    .unwrap();
                assert_eq!(&*cps, &[0x301; 64][..n]);
            }
        }
    }

    #[test]
    fn increase_capacity_retries_fragmented_graphemes() {
        let mut s = fragmented_page(false);
        let node =
            unsafe { s.increase_capacity(s.first_node(), Some(IncreaseCapacity::Styles)) }.unwrap();
        assert!(unsafe { (*node).data.capacity.grapheme_bytes } > 2048);
        check_graphemes(&s, false);
    }

    #[test]
    fn resize_retries_fragmented_first_row() {
        let mut s = fragmented_page(false);
        widen(&mut s, 300);
        assert_eq!(s.total_pages(), 1);
        assert!(unsafe { (*s.first_node()).data.capacity.grapheme_bytes } > 2048);
        check_graphemes(&s, false);
    }

    #[test]
    fn resize_retires_partial_later_row() {
        let mut s = fragmented_page(true);
        widen(&mut s, 300);
        assert_eq!(s.total_pages(), 2);
        check_graphemes(&s, true);
    }

    #[test]
    fn erase_grows_destination_for_hyperlink_dense_row() {
        for bounded in [false, true] {
            let mut s = PageList::init(80, 10, None);
            s.split(s.pin(Point::active(0, 5)).unwrap()).unwrap();
            let tracked = s.track_pin(s.pin(Point::active(3, 1)).unwrap());
            unsafe {
                let mut node = s.last_node();
                while (*node).data.usage().hyperlink_set.capacity <= 10 {
                    node = s
                        .increase_capacity(node, Some(IncreaseCapacity::HyperlinkBytes))
                        .unwrap();
                }
                let page = &mut (*node).data;
                for x in 0..10 {
                    let uri = format!("https://example.com/{x}");
                    let id = page
                        .insert_hyperlink(uri.as_bytes(), HyperlinkInsertId::Implicit(x as u32))
                        .unwrap();
                    let (row, cell) = page.get_row_and_cell(x, 0);
                    (*row).mark_written();
                    *cell = PageCell::init('A' as u32 + x as u32);
                    page.set_hyperlink(row, cell, id).unwrap();
                }
            }
            if bounded {
                s.erase_row_bounded(Point::active(0, 0), 7);
            } else {
                s.erase_row(Point::active(0, 0));
            }
            assert_eq!(
                s.point_from_pin(Tag::Active, unsafe { *tracked }),
                Some(Point::active(3, 0))
            );
            for x in 0..10 {
                let cell = s.get_cell(Point::active(x, 4)).unwrap().page_cell();
                assert_eq!(cell.codepoint(), 'A' as u32 + x as u32);
                assert!(cell.hyperlink());
            }
            s.untrack_pin(tracked);
        }
    }

    #[test]
    fn erased_rows_reset_metadata_and_renew_generations() {
        for limit in [None, Some(1), Some(10)] {
            let mut s = PageList::init(5, 3, None);
            s.split(s.pin(Point::active(0, 2)).unwrap()).unwrap();
            let first = s.first_node();
            let last = s.last_node();
            let serials = unsafe { ((*first).serial(), (*last).serial()) };
            unsafe {
                for y in 0..3 {
                    let row = s.get_cell(Point::active(0, y)).unwrap().row;
                    (*row).set_wrap(true);
                    (*row).set_wrap_continuation(true);
                    (*row).set_semantic_prompt(SemanticPrompt::Prompt);
                }
            }
            if let Some(n) = limit {
                s.erase_row_bounded(Point::active(0, 0), n);
            } else {
                s.erase_row(Point::active(0, 0));
            }
            assert!(!s.node_is_valid(first, serials.0));
            assert_eq!(s.node_is_valid(last, serials.1), limit == Some(1));
            check_default_row(&s, limit.unwrap_or(2).min(2) as u32);
        }
    }

    fn check_default_row(s: &PageList, y: u32) {
        let cell = s.get_cell(Point::active(0, y)).unwrap();
        let row = unsafe { *cell.row };
        assert!(!row.wrap());
        assert!(!row.wrap_continuation());
        assert_eq!(row.semantic_prompt(), SemanticPrompt::None);
        assert!(cell.page_cell().is_zero());
    }

    #[test]
    fn regrown_active_rows_reset_metadata() {
        let mut s = PageList::init(5, 3, None);
        for y in 0..2 {
            let row = s.get_cell(Point::active(0, y)).unwrap().row;
            unsafe {
                (*row).set_wrap(true);
                (*row).set_semantic_prompt(SemanticPrompt::Prompt);
            }
        }
        s.erase_active(1);
        for y in 0..3 {
            check_default_row(&s, y);
        }
    }

    #[test]
    fn split_and_trim_reset_retired_rows() {
        for split in [false, true] {
            let mut s = PageList::init(5, 5, None);
            let node = s.first_node();
            let serial = unsafe { (*node).serial() };
            // SAFETY: splitting and trimming keep the first page in the list.
            let old = unsafe { s.get_cell(Point::active(0, 4)).unwrap().detach() };
            unsafe {
                (*node).data.dirty = true;
                (*old.row).mark_written();
                (*old.row).set_wrap_continuation(true);
                (*old.row).set_semantic_prompt(SemanticPrompt::PromptContinuation);
                (*old.cell).set_color_palette(42);
            }
            if split {
                s.split(s.pin(Point::active(0, 3)).unwrap()).unwrap();
                assert!(unsafe { (*s.last_node()).data.dirty });
                assert_eq!(
                    s.get_cell(Point::active(0, 4))
                        .unwrap()
                        .page_cell()
                        .color_palette(),
                    42
                );
            } else {
                for rows in [4, 5] {
                    s.resize(Resize {
                        rows: Some(rows),
                        reflow: false,
                        ..Default::default()
                    });
                }
                check_default_row(&s, 4);
            }
            assert!(!s.node_is_valid(node, serial));
            // The source allocation survives both operations.
            assert!(old.page_cell().is_zero());
            assert!(!unsafe { (*old.row).wrap_continuation() });
            assert_eq!(
                unsafe { (*old.row).semantic_prompt() },
                SemanticPrompt::None
            );
        }
    }

    #[test]
    fn compact_then_clone_grow_and_reset() {
        let mut s = PageList::init(80, 24, None);
        let marker = s.get_cell(Point::active(1, 2)).unwrap();
        unsafe {
            (*marker.row).mark_written();
            *marker.cell = PageCell::init('X' as u32);
        }
        let node = s.compact(s.first_node()).unwrap();
        assert_eq!(unsafe { (*node).data.capacity.rows }, 24);
        assert!(s.page_size_bytes() < super::super::std_size());
        let copy = s.clone(Point::screen(0, 0), None, None);
        assert_eq!(
            copy.get_cell(Point::active(1, 2))
                .unwrap()
                .page_cell()
                .codepoint(),
            'X' as u32
        );
        assert!(s.grow());
        assert_eq!(s.total_pages(), 2);
        assert_eq!(s.total_rows(), 25);
        s.reset();
        assert_eq!(s.total_rows(), 24);
        assert_eq!(s.total_pages(), 1);
        // Only explicit compaction uses exact backing. Clones and resets use pool items.
        assert_eq!(s.page_size_bytes(), super::super::std_size());
        assert_eq!(copy.page_size_bytes(), s.page_size_bytes());
    }

    #[test]
    fn compact_after_increasing_first_page_preserves_pins_and_neighbors() {
        let mut s = PageList::init(80, 24, None);
        s.split(s.pin(Point::active(0, 12)).unwrap()).unwrap();
        let second = s.last_node();
        let tracked = s.track_pin(s.pin(Point::active(5, 10)).unwrap());
        unsafe {
            let mut node = s.first_node();
            let original = (*node).data.capacity.styles;
            node = s
                .increase_capacity(node, Some(IncreaseCapacity::Styles))
                .unwrap();
            assert_eq!((*node).data.capacity.styles, original * 2);
            assert_eq!((*second).data.capacity.styles, original);
            while (*node).data.byte_len() <= crate::page::size_of_std_page() {
                node = s
                    .increase_capacity(node, Some(IncreaseCapacity::GraphemeBytes))
                    .unwrap();
            }
            let compacted = s.compact(node).unwrap();
            assert!((*compacted).data.byte_len() < crate::page::size_of_std_page());
            assert_eq!((*tracked).node, compacted);
            assert_eq!((*compacted).next, second);
            assert_eq!((*second).prev, compacted);
        }
        s.untrack_pin(tracked);
    }

    #[test]
    fn increase_capacity_from_zero_dimensions() {
        let mut s = PageList::init(80, 24, None);
        let mut node = s.compact(s.first_node()).unwrap();
        unsafe {
            let cap = (*node).data.capacity;
            assert_eq!(
                (
                    cap.styles,
                    cap.grapheme_bytes,
                    cap.string_bytes,
                    cap.hyperlink_bytes,
                    cap.hyperlink_cells
                ),
                (0, 0, 0, 0, 0)
            );
            for dim in [
                IncreaseCapacity::Styles,
                IncreaseCapacity::GraphemeBytes,
                IncreaseCapacity::StringBytes,
                IncreaseCapacity::HyperlinkBytes,
                IncreaseCapacity::HyperlinkCells,
            ] {
                node = s.increase_capacity(node, Some(dim)).unwrap();
            }
            assert_eq!((*node).data.capacity, crate::page::Capacity::new(80, 24));
        }
    }

    #[test]
    fn increase_capacity_projects_style_and_grapheme_density() {
        use crate::page::style::{Flags, Style};
        let mut s = PageList::init(2, 2, Some(0));
        unsafe {
            let page = &mut (*s.first_node()).data;
            let original = page.capacity;
            let style = Style {
                flags: Flags {
                    bold: true,
                    ..Flags::default()
                },
                ..Style::default()
            };
            let mem = page.memory_mut();
            for y in 0..2 {
                for x in 0..2 {
                    write_graphemes(page, x, y, 2);
                    let (row, cell) = page.get_row_and_cell(x, y);
                    (*row).set_styled(true);
                    (*cell).set_style_id(page.styles().add(mem, style).unwrap());
                }
            }
            let node = s
                .increase_capacity(s.first_node(), Some(IncreaseCapacity::Styles))
                .unwrap();
            let node = s
                .increase_capacity(node, Some(IncreaseCapacity::GraphemeBytes))
                .unwrap();
            let page = &(*node).data;
            assert_eq!(page.capacity.styles, original.styles * 32);
            assert_eq!(page.capacity.grapheme_bytes, original.grapheme_bytes * 32);
            assert_eq!(page.grapheme_count(), 4);
            for y in 0..2 {
                for x in 0..2 {
                    let (_, cell) = page.get_row_and_cell(x, y);
                    assert_eq!(*page.style_by_id((*cell).style_id()), style);
                    assert_eq!(&*page.lookup_grapheme(cell).unwrap(), &[0x301, 0x301]);
                }
            }
        }
    }

    #[test]
    fn increase_capacity_projects_links_independently() {
        use crate::page::InsertHyperlinkError;
        let mut s = PageList::init(80, 1, None);
        let rows = unsafe { (*s.first_node()).data.capacity.rows };
        // Check the page at each growth boundary, not after each of the
        // thousands of individual cell writes.
        unsafe { (*s.first_node()).data.pause_integrity_checks(true) };
        let mut grows = [0; 3];
        for y in 0..rows {
            if y != 0 {
                assert!(!s.grow());
            }
            let uri = format!("http://example.com/{y}");
            loop {
                let node = s.last_node();
                let page = unsafe { &mut (*node).data };
                let old = page.capacity;
                let (dim, idx) = match page
                    .insert_hyperlink(uri.as_bytes(), HyperlinkInsertId::Implicit(y.into()))
                {
                    Err(InsertHyperlinkError::StringsOutOfMemory) => {
                        (IncreaseCapacity::StringBytes, 0)
                    }
                    Err(InsertHyperlinkError::SetOutOfMemory) => {
                        (IncreaseCapacity::HyperlinkBytes, 1)
                    }
                    Err(InsertHyperlinkError::SetNeedsRehash) => {
                        panic!("fresh links need no rehash")
                    }
                    Ok(id) => {
                        let mem = page.memory_mut();
                        let mut failed = false;
                        unsafe {
                            for x in 0..8 {
                                let (row, cell) = page.get_row_and_cell(x, y as usize);
                                (*row).mark_written();
                                if x != 0 {
                                    page.hyperlink_set_mut().use_id(mem, id);
                                }
                                if page.set_hyperlink(row, cell, id).is_err() {
                                    page.hyperlink_set_mut().release(mem, id);
                                    failed = true;
                                    break;
                                }
                                (*cell).set_codepoint('A' as u32);
                            }
                        }
                        if !failed {
                            break;
                        }
                        (IncreaseCapacity::HyperlinkCells, 2)
                    }
                };
                grows[idx] += 1;
                page.pause_integrity_checks(false);
                page.assert_integrity();
                let grown = unsafe { s.increase_capacity(node, Some(dim)) }.unwrap();
                unsafe { (*grown).data.pause_integrity_checks(true) };
                let cap = unsafe { (*grown).data.capacity };
                if dim == IncreaseCapacity::HyperlinkCells {
                    assert!(cap.hyperlink_cells > old.hyperlink_cells);
                    assert_eq!(
                        cap,
                        crate::page::Capacity {
                            hyperlink_cells: cap.hyperlink_cells,
                            ..old
                        }
                    );
                }
            }
        }
        let page = unsafe { &mut (*s.first_node()).data };
        page.pause_integrity_checks(false);
        page.assert_integrity();
        assert_eq!(page.usage().hyperlink_set.used, rows as usize);
        assert_eq!(page.hyperlink_count(), rows as usize * 8);
        assert_eq!(grows, [1, 1, 1]);
    }

    #[test]
    fn wider_columns_fill_each_page_before_splitting() {
        let mut s = PageList::init(100, 150, None);
        assert_eq!(s.total_pages(), 1);
        for y in 0..150 {
            let marker = s.get_cell(Point::active(0, y)).unwrap();
            unsafe {
                (*marker.row).mark_written();
                *marker.cell = PageCell::init('A' as u32 + y);
            }
        }
        for cols in [500, 750] {
            widen(&mut s, cols);
            assert_eq!(s.total_rows(), 150);
            assert!(s.total_pages() > 1);
            let mut node = s.first_node();
            let mut y = 0;
            while !node.is_null() {
                unsafe {
                    let page = &(*node).data;
                    assert_eq!(page.size.cols, cols);
                    if node != s.last_node() {
                        assert_eq!(page.size.rows, page.capacity.rows);
                    }
                    for i in 0..page.size.rows {
                        let (_, cell) = page.get_row_and_cell(0, i as usize);
                        assert_eq!((*cell).codepoint(), 'A' as u32 + y);
                        y += 1;
                    }
                    node = (*node).next;
                }
            }
            assert_eq!(y, 150);
        }
    }

    #[test]
    fn bounded_erase_shifts_only_pins_in_range_across_pages() {
        let mut s = PageList::init(80, 10, None);
        s.split(s.pin(Point::active(0, 5)).unwrap()).unwrap();
        let tracked = [3, 4, 5, 8, 9].map(|y| s.track_pin(s.pin(Point::active(0, y)).unwrap()));
        s.erase_row_bounded(Point::active(0, 4), 4);
        for (p, y) in tracked.into_iter().zip([3, 3, 4, 7, 9]) {
            assert_eq!(
                s.point_from_pin(Tag::Active, unsafe { *p }),
                Some(Point::active(0, y))
            );
            s.untrack_pin(p);
        }
        for y in 4..8 {
            assert!(s.is_dirty(Point::active(0, y)));
        }
    }

    #[test]
    fn split_middle_page_preserves_links() {
        let mut s = PageList::init(10, 12, None);
        let first = s.first_node();
        s.split(Pin::with(first, 4, 0)).unwrap();
        let middle = s.last_node();
        s.split(Pin::with(middle, 4, 0)).unwrap();
        let last = s.last_node();
        unsafe {
            assert_eq!(s.first_node(), first);
            assert!((*first).prev.is_null());
            assert_eq!((*first).next, middle);
            assert_eq!((*middle).prev, first);
            assert_eq!((*middle).next, last);
            assert_eq!((*last).prev, middle);
            assert!((*last).next.is_null());
            for node in [first, middle, last] {
                assert_eq!((*node).data.size.rows, 4);
            }
        }
    }
}
