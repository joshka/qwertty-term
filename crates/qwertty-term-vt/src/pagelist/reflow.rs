//! Column-resize reflow: `resizeCols` + `ReflowCursor`.
//!
//! Port of `PageList.zig:1417-3067 (vt-1.1.0)`. Reflow is triggered only by column changes;
//! it eagerly rewrites the whole page list into pages of the new width, re-wrapping
//! (shrinking cols) or unwrapping (growing cols) text and remapping tracked pins.

use super::iter::Direction;
use super::ops::IncreaseCapacity;
use super::pin::Pin;
use super::resize::{BlankExtent, ResizeBlank, ResizeCursor};
use super::{Node, PageList};
use crate::page::size::CellCountInt;
use crate::page::{
    Capacity, Cell as PageCell, ContentTag, Page, ReflowManagedError, Row, SemanticPrompt, Wide,
};
use crate::point::{Point, Tag};

/// The kitty placeholder codepoint (U+10EEEE), always tracked. Mirrors the page layer.
const KITTY_PLACEHOLDER: u32 = 0x10EEEE;

/// Result of writing a single cell during reflow.
enum WriteResult {
    Success,
    Repeat,
    SkipNext,
}

impl PageList {
    /// Resize columns with reflow. Port of `resizeCols`.
    pub(crate) fn resize_cols(
        &mut self,
        cols: CellCountInt,
        cursor: Option<ResizeCursor>,
        pull_scrollback: bool,
        blank: Option<ResizeBlank>,
    ) {
        debug_assert_ne!(cols, self.cols);

        // preserved_cursor setup.
        struct Preserved {
            tracked_pin: *mut Pin,
            untrack: bool,
            remaining_rows: usize,
            wrapped_rows: usize,
        }

        let active_top = (!pull_scrollback).then(|| self.track_pin(self.active_top_left()));
        let preserved = cursor.and_then(|c| {
            let p = match c.pin {
                Some(pin) => unsafe { *pin },
                None => self.pin(Point::active(c.x, c.y as u32))?,
            };
            let active_pin = self.pin(Point::active(0, 0));
            let wrapped = {
                let mut wrapped = 0usize;
                let skip = if let Some(ap) = active_pin {
                    unsafe { p.before(ap) }
                } else {
                    false
                };
                if !skip {
                    let mut it = unsafe { p.row_iterator(Direction::LeftUp, active_pin) };
                    while let Some(next) = unsafe { it.next() } {
                        if unsafe { (*next.row_and_cell().0).wrap_continuation() } {
                            wrapped += 1;
                        }
                    }
                }
                wrapped
            };
            let tracked_pin = match c.pin {
                Some(pin) => pin,
                None => self.track_pin(p),
            };
            Some(Preserved {
                tracked_pin,
                untrack: c.pin.is_none(),
                remaining_rows: (self.rows as usize).saturating_sub(c.y as usize + 1),
                wrapped_rows: wrapped,
            })
        });

        // Run the reflow, tracking the preserved cursor pin (if any) so it is
        // remapped into the new layout.
        let cursor_pin = preserved.as_ref().map(|c| c.tracked_pin);
        self.resize_cols_reflow(cols, cursor_pin, blank);

        // Keep the active boundary fixed even when reflow drops trailing blanks.
        if let Some(top) = active_top {
            if let Some(pt) = self.point_from_pin(Tag::Active, unsafe { *top }) {
                self.grow_rows(pt.coord().y as usize);
            }
            self.untrack_pin(top);
        }

        // Preserved-cursor growth.
        if let Some(c) = preserved {
            'cursor: {
                if active_top.is_some() {
                    break 'cursor;
                }
                let active_pt = match self.point_from_pin(Tag::Active, unsafe { *c.tracked_pin }) {
                    Some(pt) => pt,
                    None => break 'cursor,
                };
                let active_pin = self.pin(Point::active(0, 0));
                let wrapped = {
                    let mut wrapped = 0usize;
                    let mut row_it =
                        unsafe { (*c.tracked_pin).row_iterator(Direction::LeftUp, active_pin) };
                    while let Some(next) = unsafe { row_it.next() } {
                        if unsafe { (*next.row_and_cell().0).wrap_continuation() } {
                            wrapped += 1;
                        }
                    }
                    wrapped
                };
                let current = (self.rows as usize).saturating_sub(active_pt.coord().y as usize + 1);
                let mut req_rows = c.remaining_rows;
                req_rows = req_rows.saturating_sub(wrapped.saturating_sub(c.wrapped_rows));
                req_rows = req_rows.saturating_sub(current);
                while req_rows > 0 {
                    self.grow();
                    req_rows -= 1;
                }
            }
            if c.untrack {
                self.untrack_pin(c.tracked_pin);
            }
        }
    }

    /// The core reflow body shared by both the cursor and no-cursor paths of
    /// `resize_cols`: sets `cols`, creates the first rewritten page, orphans the old
    /// list, drives a [`ReflowCursor`] over every old row (remapping `cursor_pin`),
    /// grows to at least the active row count, and fixes the viewport if unwrapping
    /// landed the pin in the active area. Port of `resizeCols` (`:1490-1629`).
    fn resize_cols_reflow(
        &mut self,
        cols: CellCountInt,
        cursor_pin: Option<*mut Pin>,
        blank: Option<ResizeBlank>,
    ) {
        self.cols = cols;

        // Create the first rewritten node.
        let first_rewritten = {
            let page = unsafe { &(*self.pages.first).data };
            let cap = match page.capacity.adjust_cols(cols) {
                Ok(c) => c.limit_rows(),
                Err(_) => {
                    let mut cap = page.capacity;
                    cap.cols = cols;
                    cap.rows = page.size.rows.min(cap.rows);
                    cap.limit_rows()
                }
            };
            let node = self.create_page(cap);
            unsafe { (*node).data.size.rows = 1 };
            node
        };

        // Row iterator over the OLD list before we orphan it.
        let mut it = self.row_iterator(Direction::RightDown, Point::screen(0, 0), None);

        // Orphan old pages: new node becomes the only page.
        self.pages.first = first_rewritten;
        self.pages.last = first_rewritten;

        // Reflow all rows, destroying each source page once its last row is consumed.
        {
            let mut rc = ReflowCursor::init(first_rewritten);
            let mut start = blank.map(|b| b.start);
            let mut blanking = None;
            while let Some(row) = unsafe { it.next() } {
                if blanking == Some(BlankExtent::Line)
                    && unsafe { (*row.row_and_cell().0).semantic_prompt() } == SemanticPrompt::None
                {
                    blanking = None;
                }
                if start.is_some_and(|p| unsafe { (*p).node == row.node && (*p).y == row.y }) {
                    blanking = blank.map(|b| b.extent);
                    start = None;
                }
                if let Some(extent) = blanking {
                    rc.reflow_blank_row(self, row);
                    if extent == BlankExtent::Line && !unsafe { (*row.row_and_cell().0).wrap() } {
                        blanking = None;
                    }
                } else {
                    rc.reflow_row(self, row, cursor_pin);
                }
                unsafe {
                    if row.y == (*row.node).data.size.rows - 1 {
                        // Keep one consumed buffer for the next destination page.
                        if rc.recycle.is_null() && (*row.node).data.byte_len() <= super::std_size()
                        {
                            rc.recycle = row.node;
                        } else {
                            self.destroy_node(row.node);
                        }
                    }
                }
            }
            if !rc.recycle.is_null() {
                unsafe { self.destroy_node(rc.recycle) };
            }
            self.total_rows = rc.total_rows;
        }

        // Grow to at least the active row count.
        let mut node = self.pages.first;
        let mut total = 0usize;
        let mut enough = false;
        while !node.is_null() {
            total += unsafe { (*node).data.size.rows } as usize;
            if total >= self.rows as usize {
                enough = true;
                break;
            }
            node = unsafe { (*node).next };
        }
        if !enough {
            for _ in total..self.rows as usize {
                self.grow();
            }
        }

        // Fix viewport if unwrapping landed the pin in active.
        if self.viewport == super::Viewport::Pin
            && self.pin_is_active(unsafe { *self.viewport_pin })
        {
            self.viewport = super::Viewport::Active;
        }
    }
}

/// The reflow state machine. Port of `ReflowCursor`.
struct ReflowCursor {
    x: CellCountInt,
    y: CellCountInt,
    pending_wrap: bool,
    node: *mut Node,
    page_row: *mut Row,
    page_cell: *mut PageCell,
    new_rows: usize,
    total_rows: usize,
    cap_memo: Option<(*const Page, Capacity)>,
    style_cache: Option<(*const Page, u16, u16)>,
    recycle: *mut Node,
}

impl ReflowCursor {
    fn init(node: *mut Node) -> ReflowCursor {
        unsafe {
            let page = &mut (*node).data;
            let row = page.get_row(0);
            let cell = page.get_cells(row).cast::<PageCell>();
            ReflowCursor {
                x: 0,
                y: 0,
                pending_wrap: false,
                node,
                page_row: row,
                page_cell: cell,
                new_rows: 0,
                total_rows: page.size.rows as usize,
                cap_memo: None,
                style_cache: None,
                recycle: std::ptr::null_mut(),
            }
        }
    }

    #[inline]
    fn page(&self) -> *mut Page {
        unsafe { &raw mut (*self.node).data }
    }

    /// Compute the adjusted layout once per source page and flush deferred rows.
    fn begin_row(&mut self, list: &mut PageList, src: &Page) -> Capacity {
        let cap = match self.cap_memo {
            Some((page, cap)) if std::ptr::eq(page, src) => cap,
            _ => {
                let cap = src
                    .capacity
                    .adjust_cols(list.cols)
                    .unwrap_or_else(|_| Capacity {
                        cols: list.cols,
                        rows: src.size.rows.min(Capacity::std().rows),
                        ..src.capacity
                    })
                    .limit_rows();
                self.cap_memo = Some((src, cap));
                cap
            }
        };
        while self.new_rows > 0 {
            self.cursor_scroll_or_new_page(list, cap);
            self.new_rows -= 1;
        }
        cap
    }

    /// Preserve a physical row for a prompt the shell will redraw. Blank
    /// unmarked rows can be deferred unless a pin needs a destination now.
    fn reflow_blank_row(&mut self, list: &mut PageList, row: Pin) {
        unsafe {
            let src_row = row.row_and_cell().0;
            if self.new_rows == 0 && (self.x > 0 || self.pending_wrap) {
                self.new_rows = 1;
            }
            let on_row = |p: *mut Pin| (*p).node == row.node && (*p).y == row.y;
            if (*src_row).semantic_prompt() != SemanticPrompt::None
                || list.tracked_pins.iter().copied().any(on_row)
            {
                self.begin_row(list, &(*row.node).data);
                self.copy_row_metadata(src_row);
                for &p in &list.tracked_pins {
                    if on_row(p) {
                        (*p).node = self.node;
                        (*p).y = self.y;
                        (*p).x = (*p).x.min(list.cols - 1);
                    }
                }
            }
            self.new_rows += 1;
        }
    }

    /// A run has one style and no managed data beyond that style. A wide
    /// character only qualifies if its matching tail fits in this row.
    #[inline]
    fn bulk_run_length(cells: &[PageCell]) -> usize {
        let Some(&first) = cells.first() else {
            return 0;
        };
        let codepoint = match first.content_tag() {
            ContentTag::Codepoint if !first.hyperlink() => true,
            ContentTag::BgColorPalette | ContentTag::BgColorRgb
                if !first.has_styling() && !first.hyperlink() =>
            {
                false
            }
            _ => return 0,
        };
        let pattern = |wide| {
            let mut proto = first;
            proto.set_wide(wide);
            proto.cval() & PageCell::SIMPLE_MASK
        };
        let narrow = pattern(Wide::Narrow);
        let wide = pattern(Wide::Wide);
        let tail = pattern(Wide::SpacerTail);
        let matches = |cell: PageCell| {
            (cell.cval() & PageCell::SIMPLE_MASK == narrow)
                & (!codepoint | (cell.codepoint() != KITTY_PLACEHOLDER))
        };
        let mut n = 0;
        while n < cells.len() {
            // A fixed-width, branchless reduction lets LLVM vectorize the
            // common narrow case. Restart after each matching wide pair.
            while let Some(group) = cells[n..].first_chunk::<4>() {
                if !group.iter().fold(true, |ok, &c| ok & matches(c)) {
                    break;
                }
                n += group.len();
            }
            while n < cells.len() && matches(cells[n]) {
                n += 1;
            }
            if n + 1 >= cells.len()
                || cells[n].cval() & PageCell::SIMPLE_MASK != wide
                || cells[n + 1].cval() & PageCell::SIMPLE_MASK != tail
            {
                break;
            }
            n += 2;
        }
        n
    }

    /// All cells fit on this row. Reserve their references before copying,
    /// falling back to write_cell if the destination style table is full.
    unsafe fn copy_run(&mut self, cells: &[PageCell], src: &Page) -> bool {
        unsafe {
            let count = cells.len() as u16;
            let id = cells[0].style_id();
            let dst = &mut *self.page();
            let mut mapped = id;
            if id != crate::page::style_default_id() {
                let mem = dst.memory_mut();
                if let Some((page, key, value)) = self.style_cache
                    && std::ptr::eq(page, src)
                    && key == id
                {
                    mapped = value;
                    dst.styles().use_multiple(mem, mapped, count);
                } else {
                    let style = *src.style_by_id(id);
                    let Ok(result) = dst.styles().add_with_id(mem, style, id) else {
                        return false;
                    };
                    mapped = result.unwrap_or(id);
                    if count > 1 {
                        dst.styles().use_multiple(mem, mapped, count - 1);
                    }
                    self.style_cache = Some((src, id, mapped));
                }
                (*self.page_row).set_styled(true);
            }
            let out = std::slice::from_raw_parts_mut(self.page_cell, cells.len());
            out.copy_from_slice(cells);
            if mapped != id {
                for cell in out {
                    cell.set_style_id(mapped);
                }
            }
            self.pending_wrap = self.x + count == dst.size.cols;
            let advance = count - u16::from(self.pending_wrap);
            self.x += advance;
            self.page_cell = self.page_cell.add(advance as usize);
            true
        }
    }

    /// Reflow one source row into this cursor. Port of `reflowRow`.
    fn reflow_row(&mut self, list: &mut PageList, row: Pin, cursor_pin: Option<*mut Pin>) {
        unsafe {
            let src_node = row.node;
            let src_page: *const Page = &raw const (*src_node).data;
            let src_row = row.row_and_cell().0;
            let src_y = row.y;

            let cells_base = (*src_row).cells().ptr((*src_page).memory() as *mut u8);

            // Compute cols_len: trim trailing blanks for non-wrapped rows.
            let mut cols_len = (*src_page).size.cols;
            if !(*src_row).wrap() {
                while cols_len > 0 {
                    if !(*cells_base.add(cols_len as usize - 1)).is_empty() {
                        break;
                    }
                    cols_len -= 1;
                }
                if cols_len == 0 && (*src_row).semantic_prompt() != SemanticPrompt::None {
                    cols_len = 1;
                }
            }

            // Tracked pin adjustments in the trailing-blank region.
            let dst_cols = (*self.page()).size.cols;
            let dst_x = if self.new_rows > 0 || self.pending_wrap {
                0
            } else {
                self.x
            };
            let mut row_has_pins = false;
            for &p in &list.tracked_pins {
                if (*p).node != src_node || (*p).y != src_y {
                    continue;
                }
                row_has_pins = true;
                if let Some(cp) = cursor_pin
                    && p == cp
                {
                    continue;
                }
                if (*p).x >= cols_len {
                    (*p).x = (*p).x.min(dst_cols - 1 - dst_x);
                }
                cols_len = cols_len.max((*p).x + 1);
            }
            // Cursor pin blank preservation.
            if let Some(cp) = cursor_pin
                && (*cp).node == src_node
                && (*cp).y == src_y
            {
                cols_len = cols_len.max((*cp).x + 1);
            }

            // Defer blank rows.
            if cols_len == 0 {
                if !(*src_row).wrap_continuation() {
                    self.new_rows += 1;
                }
                return;
            }

            let cap = self.begin_row(list, &*src_page);
            if !(*src_row).wrap_continuation()
                || (!self.pending_wrap
                    && (self.x == 0 || (*self.page_row).semantic_prompt() == SemanticPrompt::None))
            {
                self.copy_row_metadata(src_row);
            }

            let mut x: usize = 0;
            while x < cols_len as usize {
                if self.pending_wrap {
                    (*self.page_row).set_wrap(true);
                    self.cursor_scroll_or_new_page(list, cap);
                    self.copy_row_metadata(src_row);
                    (*self.page_row).set_wrap_continuation(true);
                    if (*self.page_row).semantic_prompt() == SemanticPrompt::Prompt {
                        (*self.page_row).set_semantic_prompt(SemanticPrompt::PromptContinuation);
                    }
                }

                (*self.page_row).set_blank(false);
                if !row_has_pins {
                    let limit = (cols_len as usize - x).min((dst_cols - self.x) as usize);
                    let window = std::slice::from_raw_parts(cells_base.add(x), limit);
                    let n = Self::bulk_run_length(window);
                    if n != 0 && self.copy_run(&window[..n], &*src_page) {
                        x += n;
                        continue;
                    }
                } else {
                    for &p in &list.tracked_pins {
                        if (*p).node == src_node && (*p).y == src_y && (*p).x as usize == x {
                            (*p).node = self.node;
                            (*p).x = self.x;
                            (*p).y = self.y;
                        }
                    }
                }
                let src_cell = cells_base.add(x);
                match self.write_cell(list, src_cell, src_page) {
                    Ok(WriteResult::Success) => x += 1,
                    Ok(WriteResult::SkipNext) => {
                        if row_has_pins {
                            for &p in &list.tracked_pins {
                                if (*p).node == src_node
                                    && (*p).y == src_y
                                    && (*p).x as usize == x + 1
                                {
                                    (*p).node = self.node;
                                    (*p).x = self.x;
                                    (*p).y = self.y;
                                }
                            }
                        }
                        x += 2;
                    }
                    Ok(WriteResult::Repeat) => {}
                    Err(()) => {
                        if self.y == 0 {
                            // Can't split; degrade.
                            x += 1;
                            self.cursor_forward();
                        } else {
                            self.move_last_row_to_new_page(list, cap);
                            self.clear_partial_cell();
                        }
                    }
                }
            }

            if !(*src_row).wrap() {
                self.new_rows += 1;
            }
        }
    }

    /// Write a single cell (unmanaged bits + managed copy). Port of `writeCell`.
    unsafe fn write_cell(
        &mut self,
        list: &mut PageList,
        cell: *const PageCell,
        src_page: *const Page,
    ) -> Result<WriteResult, ()> {
        unsafe {
            let dst_cols = (*self.page()).size.cols;

            // Half of a wide character can't move on its own. Upstream assumes
            // that background cells are narrow, but a snapshot can hold others.
            // Keep their width and drop the color.
            let mut plain = PageCell::init(0);
            let cell = match (*cell).content_tag() {
                ContentTag::BgColorPalette | ContentTag::BgColorRgb
                    if (*cell).wide() != Wide::Narrow =>
                {
                    plain.set_wide((*cell).wide());
                    &raw const plain
                }
                _ => cell,
            };

            // Basic unmanaged bits.
            match (*cell).content_tag() {
                ContentTag::Codepoint | ContentTag::CodepointGrapheme => match (*cell).wide() {
                    Wide::Narrow => *self.page_cell = *cell,
                    Wide::Wide => {
                        if dst_cols > 1 {
                            if self.x == dst_cols - 1 {
                                let mut sh = PageCell::init(0);
                                sh.set_wide(Wide::SpacerHead);
                                *self.page_cell = sh;
                                self.cursor_forward();
                                return Ok(WriteResult::Repeat);
                            } else {
                                *self.page_cell = *cell;
                            }
                        } else {
                            (*self.page_cell).set_codepoint(0);
                            (*self.page_cell).set_wide(Wide::Narrow);
                            self.cursor_forward();
                            return Ok(WriteResult::SkipNext);
                        }
                    }
                    Wide::SpacerTail => {
                        if dst_cols > 1 {
                            *self.page_cell = *cell;
                        } else {
                            return Ok(WriteResult::Success);
                        }
                    }
                    Wide::SpacerHead => {
                        return Ok(WriteResult::Success);
                    }
                },
                ContentTag::BgColorPalette | ContentTag::BgColorRgb => {
                    *self.page_cell = *cell;
                    // Upstream assumes that these never have a style or link.
                    // A snapshot can give them one, and it isn't copied here.
                    (*self.page_cell).set_style_id(crate::page::style_default_id());
                    (*self.page_cell).set_hyperlink(false);
                    self.cursor_forward();
                    return Ok(WriteResult::Success);
                }
            }

            // Reset managed markers before managed copy.
            (*self.page_cell).set_content_tag(ContentTag::Codepoint);
            (*self.page_cell).set_hyperlink(false);
            (*self.page_cell).set_style_id(crate::page::style_default_id());

            if (*cell).codepoint() == KITTY_PLACEHOLDER {
                (*self.page_row).set_kitty_virtual_placeholder(true);
            }

            // Scalar styled cells can also reuse the previous style mapping.
            if (*cell).has_styling()
                && !(*cell).has_grapheme()
                && !(*cell).hyperlink()
                && let Some((page, key, value)) = self.style_cache
                && page == src_page
                && key == (*cell).style_id()
            {
                let dst = &mut *self.page();
                let mem = dst.memory_mut();
                dst.styles().use_id(mem, value);
                (*self.page_cell).set_style_id(value);
                (*self.page_row).set_styled(true);
                self.cursor_forward();
                return Ok(WriteResult::Success);
            }

            // Managed copy (grapheme/hyperlink/style).
            match (*self.page()).reflow_copy_managed(src_page, cell, self.page_row, self.page_cell)
            {
                Ok(()) => {
                    if (*cell).has_styling() {
                        self.style_cache =
                            Some((src_page, (*cell).style_id(), (*self.page_cell).style_id()));
                    }
                    self.cursor_forward();
                    Ok(WriteResult::Success)
                }
                Err(dim) => {
                    // Grow the page and retry the whole cell.
                    let adj = match dim {
                        ReflowManagedError::Styles => Some(IncreaseCapacity::Styles),
                        ReflowManagedError::GraphemeBytes => Some(IncreaseCapacity::GraphemeBytes),
                        ReflowManagedError::HyperlinkCells => {
                            Some(IncreaseCapacity::HyperlinkCells)
                        }
                        ReflowManagedError::HyperlinkBytes => {
                            Some(IncreaseCapacity::HyperlinkBytes)
                        }
                        ReflowManagedError::StringBytes => Some(IncreaseCapacity::StringBytes),
                        ReflowManagedError::Rehash => None,
                    };
                    self.increase_capacity(list, adj)?;
                    self.clear_partial_cell();
                    Ok(WriteResult::Repeat)
                }
            }
        }
    }

    /// A managed copy may have inserted a grapheme or link before running
    /// out of a different resource. Release it before retrying this cell.
    fn clear_partial_cell(&mut self) {
        unsafe {
            let dst = &mut *self.page();
            if (*self.page_cell).has_grapheme() {
                dst.clear_grapheme(self.page_cell);
                dst.update_row_grapheme_flag(self.page_row);
            }
            if (*self.page_cell).hyperlink() {
                dst.clear_hyperlink(self.page_cell);
                dst.update_row_hyperlink_flag(self.page_row);
            }
        }
    }

    /// The row being moved may join multiple source pages. Size its side
    /// tables from the page it has already filled and retry if bitmap
    /// allocations pack worse in row order on the new page.
    fn move_last_row_to_new_page(&mut self, list: &mut PageList, mut cap: Capacity) {
        unsafe {
            debug_assert_eq!(self.y, (*self.page()).size.rows - 1);
            debug_assert!(!self.pending_wrap);

            let old_node = self.node;
            let old_page = self.page();
            let old_row = self.page_row;
            let old_x = self.x;
            let old_cap = (*old_page).capacity;
            cap.styles = cap.styles.max(old_cap.styles);
            cap.grapheme_bytes = cap.grapheme_bytes.max(old_cap.grapheme_bytes);
            cap.hyperlink_bytes = cap.hyperlink_bytes.max(old_cap.hyperlink_bytes);
            cap.hyperlink_cells = cap.hyperlink_cells.max(old_cap.hyperlink_cells);
            cap.string_bytes = cap.string_bytes.max(old_cap.string_bytes);
            let node = loop {
                let node = self.allocate_page(list, cap);
                let page = &mut (*node).data;
                let row = page.get_row(0);
                match page.clone_row_from(old_page, row, old_row) {
                    Ok(()) => break node,
                    Err(err) => {
                        list.destroy_node(node);
                        let dim = IncreaseCapacity::for_clone_error(err)
                            .expect("a fresh page cannot need rehashing");
                        cap = PageList::grown_capacity(&*old_page, cap, dim)
                            .expect("reflowed row exceeds maximum page size");
                    }
                }
            };
            list.pages.insert_after(old_node, node);
            self.change_page(node);
            self.cursor_absolute(old_x, 0);

            for &p in &list.tracked_pins {
                if (*p).node == old_node && (*p).y == (*old_page).size.rows - 1 {
                    (*p).node = self.node;
                    (*p).y = self.y;
                }
            }

            (*old_page).reset_row(old_row);
            (*old_page).size.rows -= 1;
            if (*old_page).size.rows == 0 {
                list.pages.remove(old_node);
                list.destroy_node(old_node);
            }
        }
    }

    /// Increase capacity of the current page, reinit cursor. Port of ReflowCursor
    /// `increaseCapacity`.
    unsafe fn increase_capacity(
        &mut self,
        list: &mut PageList,
        adj: Option<IncreaseCapacity>,
    ) -> Result<(), ()> {
        let old_x = self.x;
        let old_y = self.y;
        unsafe {
            (*self.page()).pause_integrity_checks(true);
            let node = list.increase_capacity(self.node, adj);
            let Ok(node) = node else {
                (*self.page()).pause_integrity_checks(false);
                return Err(());
            };
            self.change_page(node);
            self.cursor_absolute(old_x, old_y);
        }
        Ok(())
    }

    fn bottom(&self) -> bool {
        unsafe { self.y == (*self.page()).capacity.rows - 1 }
    }

    fn cursor_forward(&mut self) {
        unsafe {
            if self.x == (*self.page()).size.cols - 1 {
                self.pending_wrap = true;
            } else {
                self.page_cell = self.page_cell.add(1);
                self.x += 1;
            }
        }
    }

    fn cursor_scroll(&mut self) {
        unsafe {
            debug_assert_eq!(self.y, (*self.page()).size.rows - 1);
            debug_assert!((*self.page()).size.rows < (*self.page()).capacity.rows);
            (*self.page()).size.rows += 1;
            self.page_row = self.page_row.add(1);
            self.page_cell = (*self.page()).get_cells(self.page_row).cast::<PageCell>();
            self.pending_wrap = false;
            self.x = 0;
            self.y += 1;
        }
    }

    fn allocate_page(&mut self, list: &mut PageList, cap: Capacity) -> *mut Node {
        unsafe {
            let node = if !self.recycle.is_null()
                && (*self.recycle).data.byte_len() >= crate::page::layout_total_size(cap)
            {
                let node = std::mem::replace(&mut self.recycle, std::ptr::null_mut());
                (*node).data.reinit_with_capacity(cap);
                list.invalidate_node_layout(node);
                node
            } else {
                list.create_page(cap)
            };
            (*node).data.size.rows = 1;
            node
        }
    }

    fn change_page(&mut self, node: *mut Node) {
        *self = Self {
            new_rows: self.new_rows,
            total_rows: self.total_rows,
            recycle: self.recycle,
            ..Self::init(node)
        };
    }

    fn cursor_new_page(&mut self, list: &mut PageList, cap: Capacity) {
        let node = self.allocate_page(list, cap);
        unsafe { list.pages.insert_after(self.node, node) };
        self.change_page(node);
    }

    fn cursor_scroll_or_new_page(&mut self, list: &mut PageList, cap: Capacity) {
        let new_total = self.total_rows + 1;
        if self.bottom() {
            self.cursor_new_page(list, cap);
        } else {
            self.cursor_scroll();
        }
        self.total_rows = new_total;
    }

    fn cursor_absolute(&mut self, x: CellCountInt, y: CellCountInt) {
        unsafe {
            debug_assert!(x < (*self.page()).size.cols);
            debug_assert!(y < (*self.page()).size.rows);
            use std::cmp::Ordering;
            let row = match y.cmp(&self.y) {
                Ordering::Equal => self.page_row,
                Ordering::Less => self.page_row.sub((self.y - y) as usize),
                Ordering::Greater => self.page_row.add((y - self.y) as usize),
            };
            self.page_row = row;
            self.page_cell = (*self.page())
                .get_cells(row)
                .cast::<PageCell>()
                .add(x as usize);
            self.pending_wrap = false;
            self.x = x;
            self.y = y;
        }
    }

    fn copy_row_metadata(&mut self, other: *const Row) {
        unsafe {
            (*self.page_row).set_semantic_prompt((*other).semantic_prompt());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::HyperlinkInsertId;
    use crate::page::style::{Color, Style};
    use crate::pagelist::Resize;

    fn width(cols: u16) -> Resize {
        Resize {
            cols: Some(cols),
            ..Resize::default()
        }
    }

    fn put(list: &PageList, x: u16, y: u32, cell: PageCell) {
        let pin = list.pin(Point::screen(x, y)).unwrap();
        unsafe {
            let (row, dst) = pin.row_and_cell();
            (*row).set_blank(false);
            *dst = cell;
        }
    }

    fn get(list: &PageList, x: u16, y: u32) -> PageCell {
        list.get_cell(Point::screen(x, y)).unwrap().page_cell()
    }

    fn row(list: &PageList, y: u32) -> *mut Row {
        unsafe { list.pin(Point::screen(0, y)).unwrap().row_and_cell().0 }
    }

    #[test]
    fn resize_reflow_reuses_consumed_buffer_with_fresh_serial() {
        let cap = Capacity::std().adjust_cols(400).unwrap();
        let mut list = PageList::init(cap.cols, cap.rows, None);
        // Split early enough that the first page will have been retired
        // when the wider destination page fills up.
        list.split(list.pin(Point::screen(0, 1)).unwrap()).unwrap();
        let first = list.pages.first;
        let (mem, serial) = unsafe { ((*first).data.memory(), (*first).serial()) };
        put(&list, 0, 0, PageCell::init(65));
        put(&list, 0, u32::from(cap.rows - 1), PageCell::init(66));
        list.resize(width(500));
        assert_eq!(list.total_pages(), 2);
        assert_eq!(list.pages.last, first);
        assert!(!list.node_is_valid(first, serial));
        assert_eq!(unsafe { (*list.pages.last).data.memory() }, mem);
        assert_eq!(get(&list, 0, u32::from(cap.rows - 1)).codepoint(), 66);
        let boundary = unsafe { (*list.pages.first).data.size.rows };
        assert!(get(&list, 0, u32::from(boundary)).is_empty());
    }

    #[test]
    fn resize_reflow_from_max_cols_to_narrow() {
        let mut list = PageList::init(u16::MAX, 1, Some(0));
        list.resize(width(2));
        assert_eq!(list.cols(), 2);
        assert_eq!(list.total_rows(), 1);
    }

    #[test]
    fn resize_less_rows_and_cols_cursor_near_top_pushed_to_scrollback() {
        let mut list = PageList::init(80, 24, None);
        for y in 0..24 {
            put(&list, 79, y, PageCell::init(65));
        }
        let pin = list.track_pin(list.active_top_left());
        list.resize(Resize {
            rows: Some(20),
            cursor: Some(ResizeCursor {
                x: 0,
                y: 0,
                pin: Some(pin),
            }),
            ..width(79)
        });
        assert_eq!(list.point_from_pin(Tag::Active, unsafe { *pin }), None);
        assert_eq!(
            list.point_from_pin(Tag::Screen, unsafe { *pin }),
            Some(Point::screen(0, 0))
        );
        list.untrack_pin(pin);
    }

    #[test]
    fn resize_reflow_pin_in_blank_cells_after_line_break() {
        for (len, wrap, x, cols, expected) in [
            (3, false, 5, 8, Point::active(5, 1)),
            (6, true, 3, 8, Point::active(7, 0)),
            (6, true, 2, 3, Point::active(2, 2)),
        ] {
            let mut list = PageList::init(6, 4, None);
            put(&list, len - 1, 0, PageCell::init(65));
            put(&list, 0, 1, PageCell::init(66));
            unsafe {
                (*row(&list, 0)).set_wrap(wrap);
                (*row(&list, 1)).set_wrap_continuation(wrap);
            }
            let pin = list.track_pin(list.pin(Point::active(x, 1)).unwrap());
            list.resize(width(cols));
            assert_eq!(
                list.point_from_pin(Tag::Active, unsafe { *pin }),
                Some(expected)
            );
            assert!(unsafe { (*(*pin).row_and_cell().1).is_empty() });
            list.untrack_pin(pin);
        }
    }

    #[test]
    fn resize_reflow_less_cols_no_scrollback_pull_blank_active() {
        let mut list = PageList::init(5, 5, Some(1));
        for y in 0..5 {
            put(&list, 1, y, PageCell::init(65));
        }
        list.grow_rows(5);
        let pin = list.track_pin(list.active_top_left());
        list.resize_with_options(width(4), false, None);
        assert_eq!(list.total_rows(), 10);
        assert_eq!(
            list.point_from_pin(Tag::Active, unsafe { *pin }),
            Some(Point::active(0, 0))
        );
        list.untrack_pin(pin);
    }

    #[test]
    fn resize_reflow_semantic_prompt_marks() {
        use SemanticPrompt::{None as Output, Prompt, PromptContinuation as Cont};
        for (cols, new_cols, source, expected) in [
            (4, 2, &[(Prompt, false)][..], &[Prompt, Cont][..]),
            (
                4,
                2,
                &[(Prompt, true), (Cont, false)],
                &[Prompt, Cont, Cont, Cont],
            ),
            (2, 4, &[(Prompt, true), (Cont, false)], &[Prompt, Output]),
            (3, 4, &[(Prompt, true), (Cont, false)], &[Prompt, Cont]),
            (
                2,
                4,
                &[(Prompt, true), (Cont, false), (Prompt, true), (Cont, false)],
                &[Prompt, Prompt, Output],
            ),
            (
                4,
                2,
                &[(Output, false), (Prompt, false)],
                &[Output, Output, Prompt, Cont],
            ),
        ] {
            let mut list = PageList::init(cols, 4, Some(0));
            for (y, &(mark, wrap)) in source.iter().enumerate() {
                put(&list, cols - 1, y as u32, PageCell::init(65));
                unsafe {
                    let r = &mut *row(&list, y as u32);
                    r.set_semantic_prompt(mark);
                    r.set_wrap(wrap);
                    r.set_wrap_continuation(y > 0 && source[y - 1].1);
                }
            }
            list.resize(width(new_cols));
            for (y, &mark) in expected.iter().enumerate() {
                assert_eq!(unsafe { (*row(&list, y as u32)).semantic_prompt() }, mark);
            }
        }
    }

    #[test]
    fn resize_reflow_prompt_redraw_preserves_pins_and_output_boundary() {
        for extent in [BlankExtent::Line, BlankExtent::ToBottom] {
            let mut list = PageList::init(6, 4, None);
            for y in 0..3 {
                put(&list, 0, y, PageCell::init(65 + y));
            }
            unsafe {
                (*row(&list, 0)).set_wrap(true);
                (*row(&list, 0)).set_semantic_prompt(SemanticPrompt::Prompt);
                (*row(&list, 1)).set_wrap_continuation(true);
                (*row(&list, 1)).set_wrap(true);
                (*row(&list, 1)).set_semantic_prompt(SemanticPrompt::PromptContinuation);
                (*row(&list, 2)).set_wrap_continuation(true);
            }
            let start = list.track_pin(list.active_top_left());
            let pin = list.track_pin(list.pin(Point::active(5, 1)).unwrap());
            list.resize_with_options(width(3), true, Some(ResizeBlank { start, extent }));
            assert!(get(&list, 0, 0).is_empty() && get(&list, 0, 1).is_empty());
            assert_eq!(
                list.point_from_pin(Tag::Active, unsafe { *pin }),
                Some(Point::active(2, 1))
            );
            assert_eq!(
                get(&list, 0, 2).codepoint(),
                if extent == BlankExtent::Line { 67 } else { 0 }
            );
            list.untrack_pin(pin);
        }
    }

    fn wide_pair() -> [PageCell; 2] {
        let mut cells = [PageCell::init(0x4e00), PageCell::init(0)];
        cells[0].set_wide(Wide::Wide);
        cells[1].set_wide(Wide::SpacerTail);
        cells
    }

    #[test]
    fn resize_reflow_less_cols_wide_char_bulk_run() {
        for (cols, styled, mixed) in [
            (4, false, false),
            (5, false, false),
            (4, true, false),
            (5, true, true),
        ] {
            let mut list = PageList::init(12, 5, None);
            // Row zero has the viewport pin. Put the data on an unpinned row.
            let mut cells = wide_pair().repeat(6);
            if mixed {
                cells[2] = PageCell::init(65);
                cells[3] = PageCell::init(66);
                cells[8] = PageCell::init(67);
                cells[9] = PageCell::init(68);
            }
            let style = Style {
                fg_color: Color::Palette(9),
                ..Default::default()
            };
            if styled {
                unsafe {
                    let page = &mut (*list.pages.first).data;
                    let mem = page.memory_mut();
                    let id = page.styles().add(mem, style).unwrap();
                    page.styles().use_multiple(mem, id, 11);
                    (*row(&list, 1)).set_styled(true);
                    for c in &mut cells {
                        c.set_style_id(id);
                    }
                }
            }
            for (x, &c) in cells.iter().enumerate() {
                put(&list, x as u16, 1, c);
            }
            assert_eq!(ReflowCursor::bulk_run_length(&cells), 12);
            list.resize(width(cols));
            if cols == 5 && !mixed {
                assert_eq!(get(&list, 4, 1).wide(), Wide::SpacerHead);
                assert_eq!(get(&list, 4, 2).wide(), Wide::SpacerHead);
            }
            assert_eq!(get(&list, 0, 2).wide(), Wide::Wide);
            assert_eq!(get(&list, 1, 2).wide(), Wide::SpacerTail);
            assert!(unsafe { (*row(&list, 1)).wrap() });
            list.resize(width(12));
            for (x, c) in cells.iter().enumerate() {
                let actual = get(&list, x as u16, 1);
                assert_eq!(actual.wide(), c.wide());
                assert_eq!(actual.codepoint(), c.codepoint());
                assert_eq!(actual.has_styling(), styled);
                if styled {
                    assert_eq!(
                        unsafe { *(*list.pages.first).data.style_by_id(actual.style_id()) },
                        style
                    );
                }
            }
            unsafe { (*list.pages.first).data.verify_integrity().unwrap() };
        }
    }

    #[test]
    fn resize_reflow_wide_char_bulk_run_degenerate_spacer_tail_style() {
        let mut list = PageList::init(4, 2, None);
        let mut pair = wide_pair();
        unsafe {
            let page = &mut (*list.pages.first).data;
            let mem = page.memory_mut();
            let id = page
                .styles()
                .add(
                    mem,
                    Style {
                        fg_color: Color::Palette(9),
                        ..Default::default()
                    },
                )
                .unwrap();
            pair[0].set_style_id(id);
            (*row(&list, 1)).set_styled(true);
        }
        assert_eq!(ReflowCursor::bulk_run_length(&pair), 0);
        put(&list, 0, 1, pair[0]);
        put(&list, 1, 1, pair[1]);
        put(&list, 2, 1, PageCell::init(65));
        list.resize(width(3));
        assert!(get(&list, 0, 1).has_styling());
        assert!(!get(&list, 1, 1).has_styling());
        assert_eq!(get(&list, 2, 1).codepoint(), 65);
    }

    fn joined_pages(cols: u16) -> PageList {
        let mut list = PageList::init(cols, 3, None);
        list.split(list.pin(Point::screen(0, 2)).unwrap()).unwrap();
        unsafe {
            (*row(&list, 1)).set_wrap(true);
            (*row(&list, 2)).set_wrap_continuation(true);
        }
        list
    }

    #[test]
    fn resize_reflow_hyperlink_dupe_string_alloc_chunk_rounding() {
        for explicit in [true, false] {
            let mut list = joined_pages(2);
            let bytes = unsafe { (*list.pages.first).data.capacity.string_bytes as usize };
            unsafe {
                // With just two 32-byte chunks left, a 33-byte URI and
                // 31-byte explicit ID need three despite their 64-byte sum.
                for (node, x, y, uri, id) in [
                    (
                        list.pages.first,
                        1,
                        1,
                        vec![b'a'; bytes - 64],
                        HyperlinkInsertId::Implicit(1),
                    ),
                    (
                        list.pages.last,
                        0,
                        0,
                        vec![b'b'; if explicit { 33 } else { bytes - 1 }],
                        if explicit {
                            HyperlinkInsertId::Explicit(&[b'i'; 31])
                        } else {
                            HyperlinkInsertId::Implicit(2)
                        },
                    ),
                ] {
                    let page = &mut (*node).data;
                    let (row, cell) = page.get_row_and_cell(x, y);
                    (*row).mark_written();
                    *cell = PageCell::init(65);
                    if x == 0 {
                        // The grapheme has already been inserted when link
                        // allocation fails. The retry must not leak it.
                        page.append_grapheme(row, cell, 0x301).unwrap();
                    }
                    let link = page.insert_hyperlink(&uri, id).unwrap();
                    page.set_hyperlink(row, cell, link).unwrap();
                }
                list.resize(width(3));
                let page = &(*list.pages.first).data;
                assert!(page.capacity.string_bytes as usize > bytes);
                assert_eq!(page.grapheme_count(), 1);
                assert_eq!(page.hyperlink_count(), 2);
                let (_, cell) = page.get_row_and_cell(2, 1);
                assert_eq!(&*page.lookup_grapheme(cell).unwrap(), &[0x301]);
                assert!(page.lookup_hyperlink(cell).is_some());
                page.verify_integrity().unwrap();
            }
        }
    }

    #[test]
    fn resize_reflow_exceeds_style_memory_forcing_capacity_increase() {
        let cols = Capacity::std().styles - 1;
        let mut list = joined_pages(cols);
        let mut expected = Vec::new();
        unsafe {
            for (node, y, offset) in [(list.pages.first, 1, 0), (list.pages.last, 0, cols)] {
                let page = &mut (*node).data;
                let mem = page.memory_mut();
                for x in 0..cols {
                    let style = Style {
                        fg_color: Color::Palette((x + offset) as u8),
                        ..Default::default()
                    };
                    let Ok(id) = page.styles().add(mem, style) else {
                        break;
                    };
                    let (row, cell) = page.get_row_and_cell(x as usize, y);
                    (*row).mark_written();
                    (*row).set_styled(true);
                    *cell = PageCell::init(65);
                    (*cell).set_style_id(id);
                    expected.push((x + offset, style));
                }
            }
            list.resize(width(2 * cols));
            let page = &(*list.pages.first).data;
            assert!(page.capacity.styles > cols + 1);
            for (x, style) in expected {
                let id = get(&list, x, 1).style_id();
                assert_ne!(id, 0);
                assert_eq!(*page.style_by_id(id), style);
            }
            page.verify_integrity().unwrap();
        }
    }

    #[test]
    fn resize_reflow_moves_a_joined_row_that_outgrew_its_source_page() {
        let mut list = joined_pages(20);
        unsafe {
            // Each half takes more than half the original page's grapheme
            // space. Simulate a later exhausted side table by moving the
            // joined row with its original (now undersized) source capacity.
            let src_cap = (*list.pages.last).data.capacity;
            let cps = [0x301; 64];
            for (node, y) in [(list.pages.first, 1), (list.pages.last, 0)] {
                let page = &mut (*node).data;
                // The bitmap rounds 512 bytes up to one 1024-byte word.
                for x in 0..3 {
                    let (row, cell) = page.get_row_and_cell(x, y);
                    (*row).mark_written();
                    *cell = PageCell::init(65);
                    page.set_graphemes(row, cell, &cps).unwrap();
                }
            }
            list.resize(width(40));
            let pin = list.track_pin(list.pin(Point::screen(20, 1)).unwrap());
            // The active area was padded to three rows after reflow.
            list.resize(Resize {
                rows: Some(2),
                ..Default::default()
            });
            let mut cursor = ReflowCursor::init(list.pages.first);
            cursor.cursor_absolute(23, 1);
            cursor.move_last_row_to_new_page(&mut list, src_cap.adjust_cols(40).unwrap());
            assert_eq!((*pin).node, list.pages.last);
            assert_eq!((*pin).y, 0);
            let page = &(*list.pages.last).data;
            assert!(page.capacity.grapheme_bytes > src_cap.grapheme_bytes);
            for x in [0, 1, 2, 20, 21, 22] {
                let (_, c) = page.get_row_and_cell(x, 0);
                assert_eq!(&*page.lookup_grapheme(c).unwrap(), &cps[..]);
            }
            list.untrack_pin(pin);
            list.assert_integrity();
        }
    }

    #[test]
    fn reflow_retries_linked_grapheme_after_moving_a_row_out_of_a_full_set() {
        // Force the move branch, not just a successful capacity increase.
        // ID zero is reserved. Give the first page exactly enough cells for
        // the largest link set and put the linked grapheme on a separate page.
        let probe = Page::init(Capacity {
            hyperlink_bytes: u16::MAX,
            ..Capacity::new(2, 1)
        });
        let count = probe.usage().hyperlink_set.capacity - 1;
        let rows = u16::try_from(count.div_ceil(2)).unwrap();
        let mut list = PageList::init(2, rows + 1, None);
        let boundary = list.pin(Point::screen(0, rows.into())).unwrap();
        list.split(boundary).unwrap();
        let tracked = list.track_pin(list.pin(Point::screen(0, rows.into())).unwrap());
        // SAFETY: capacity changes replace only the first node. Reacquire
        // each page after growth and the tracked cell after reflow.
        unsafe {
            let mut first = list.first_node();
            for dim in [
                IncreaseCapacity::HyperlinkBytes,
                IncreaseCapacity::HyperlinkCells,
                IncreaseCapacity::StringBytes,
            ] {
                while match dim {
                    IncreaseCapacity::HyperlinkBytes => {
                        (*first).data.capacity.hyperlink_bytes < u16::MAX
                    }
                    IncreaseCapacity::HyperlinkCells => (*first).data.hyperlink_capacity() <= count,
                    _ => (*first).data.usage().string_bytes.capacity <= count * 32,
                } {
                    first = list.increase_capacity(first, Some(dim)).unwrap();
                }
            }
            let page = &mut (*first).data;
            page.pause_integrity_checks(true);
            for i in 0..count {
                let id = page
                    .insert_hyperlink(b"u", HyperlinkInsertId::Implicit(i as u32))
                    .unwrap();
                let (row, cell) = page.get_row_and_cell(i % 2, i / 2);
                (*row).mark_written();
                *cell = PageCell::init(65);
                page.set_hyperlink(row, cell, id).unwrap();
            }
            page.pause_integrity_checks(false);
            page.verify_integrity().unwrap();
            let page = &mut (*list.last_node()).data;
            let (row, cell) = page.get_row_and_cell(0, 0);
            (*row).mark_written();
            *cell = PageCell::init(97);
            page.append_grapheme(row, cell, 0x301).unwrap();
            let id = page
                .insert_hyperlink(b"u", HyperlinkInsertId::Implicit(count as u32))
                .unwrap();
            page.set_hyperlink(row, cell, id).unwrap();
            list.resize(width(1));
            let (_, cell) = (*tracked).row_and_cell();
            let page = &(*(*tracked).node).data;
            assert_ne!((*tracked).node, list.first_node());
            assert_eq!((*cell).codepoint(), 97);
            assert_eq!(&*page.lookup_grapheme(cell).unwrap(), &[0x301]);
            assert!(page.lookup_hyperlink(cell).is_some());
            page.verify_integrity().unwrap();
        }
        list.untrack_pin(tracked);
    }

    #[test]
    fn resize_reflow_moves_a_row_that_packs_worse_on_its_own() {
        let mut list = PageList::init(24, 2, None);
        unsafe {
            let mut node = list.pages.first;
            while (*node).data.capacity.grapheme_bytes < 4096 {
                node = list
                    .increase_capacity(node, Some(IncreaseCapacity::GraphemeBytes))
                    .unwrap();
            }
            let page = &mut (*node).data;
            assert_eq!(page.capacity.grapheme_bytes, 4096);
            let cap = page.capacity;
            let cps = [0x301; 64];
            // The prefix changes which groups fit in each 64-chunk word.
            let lengths = [
                16, 13, 13, 13, 13, 13, 13, 16, 16, 16, 13, 10, 16, 10, 13, 16, 13,
            ];
            for (x, y, n) in std::iter::once((0, 0, 12))
                .chain(lengths.iter().enumerate().map(|(x, &n)| (x, 1, n)))
            {
                let (row, cell) = page.get_row_and_cell(x, y);
                (*row).mark_written();
                *cell = PageCell::init(65);
                page.set_graphemes(row, cell, &cps[..n * 4]).unwrap();
            }
            let mut cursor = ReflowCursor::init(node);
            cursor.cursor_absolute(lengths.len() as u16, 1);
            cursor.move_last_row_to_new_page(&mut list, cap);
            let page = &(*list.pages.last).data;
            assert!(page.capacity.grapheme_bytes > 4096);
            for (x, n) in lengths.into_iter().enumerate() {
                let (_, c) = page.get_row_and_cell(x, 0);
                assert_eq!(&*page.lookup_grapheme(c).unwrap(), &cps[..n * 4]);
            }
            list.assert_integrity();
        }
    }
}
