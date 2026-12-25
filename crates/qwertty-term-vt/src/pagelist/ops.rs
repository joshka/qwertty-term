//! Core mutating operations: grow, scroll, erase, clone, page create/destroy,
//! capacity increase (port of the corresponding PageList methods).

use std::marker::PhantomData;

use super::iter::Direction;
use super::pin::{Overflow, Pin};
use super::{Node, PageList, Viewport, std_size};
use crate::highlight::Untracked;
use crate::page::size::CellCountInt;
use crate::page::{Capacity, CloneFromError, Page, SemanticContent};
use crate::point::{Point, Tag};

/// Which capacity dimension to grow. Port of `IncreaseCapacity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncreaseCapacity {
    Styles,
    GraphemeBytes,
    HyperlinkBytes,
    HyperlinkCells,
    StringBytes,
}

impl IncreaseCapacity {
    /// A rehash rebuilds the sets without growing a dimension.
    pub(crate) fn for_clone_error(err: CloneFromError) -> Option<Self> {
        match err {
            CloneFromError::StyleSetNeedsRehash | CloneFromError::HyperlinkSetNeedsRehash => None,
            CloneFromError::StyleSetOutOfMemory => Some(Self::Styles),
            CloneFromError::StringAllocOutOfMemory => Some(Self::StringBytes),
            CloneFromError::HyperlinkSetOutOfMemory => Some(Self::HyperlinkBytes),
            CloneFromError::HyperlinkMapOutOfMemory => Some(Self::HyperlinkCells),
            CloneFromError::GraphemeMapOutOfMemory | CloneFromError::GraphemeAllocOutOfMemory => {
                Some(Self::GraphemeBytes)
            }
        }
    }
}

/// Scrollbar state. Port of `PageList.Scrollbar`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scrollbar {
    pub total: usize,
    pub offset: usize,
    pub len: usize,
}

/// A scroll behavior. Port of `PageList.Scroll`.
#[derive(Debug, Clone, Copy)]
pub enum Scroll {
    Active,
    Top,
    Row(usize),
    DeltaRow(isize),
    DeltaPrompt(isize),
    /// Does nothing if the pin is not in the list.
    Pin(Pin),
}

/// A cell reference, valid until the page list changes. Port of `PageList.Cell`.
///
/// ```compile_fail,E0502
/// use qwertty_term_vt::pagelist::PageList;
/// use qwertty_term_vt::point::Point;
///
/// let mut pages = PageList::init(80, 24, None);
/// let cell = pages.get_cell(Point::active(0, 0)).unwrap();
/// pages.grow();
/// cell.page_cell();
/// ```
#[derive(Clone, Copy)]
pub struct Cell<'t> {
    /// Keeps the list from changing or going away while the pointers below are in use.
    pub(crate) pages: PhantomData<&'t PageList>,
    pub(crate) node: *mut Node,
    pub(crate) row: *mut crate::page::Row,
    pub(crate) cell: *mut crate::page::Cell,
    pub row_idx: CellCountInt,
    pub col_idx: CellCountInt,
}

impl Cell<'_> {
    /// For tests that change the list and then look at the same cell.
    ///
    /// # Safety
    /// The page must stay in the list while the result is in use.
    #[cfg(test)]
    pub(crate) unsafe fn detach(self) -> Cell<'static> {
        Cell {
            pages: PhantomData,
            ..self
        }
    }

    /// Dirty state. Port of `Cell.isDirty`.
    pub fn is_dirty(&self) -> bool {
        unsafe {
            (*self.node).data.mem();
            (*self.node).data.dirty || (*self.row).dirty()
        }
    }

    /// The underlying page cell (copy).
    pub fn page_cell(&self) -> crate::page::Cell {
        unsafe {
            (*self.node).data.mem();
            *self.cell
        }
    }

    /// The absolute screen point of this cell. Port of `Cell.screenPoint`.
    pub fn screen_point(&self) -> Point {
        let mut y = self.row_idx as u32;
        let mut node = self.node;
        unsafe {
            while !(*node).prev.is_null() {
                y += (*(*node).prev).data.size.rows as u32;
                node = (*node).prev;
            }
        }
        Point::screen(self.col_idx, y)
    }
}

impl PageList {
    // ---- page create / destroy ----

    /// Create a new page node (not added to the list; updates byte accounting).
    /// Port of `createPage`.
    pub(crate) fn create_page(&mut self, cap: Capacity) -> *mut Node {
        let node = self.pool.allocate_node(cap, self.page_serial);
        let byte_len = unsafe { (*node).data.byte_len() };
        self.page_serial += 1;
        self.page_size += byte_len;
        // The freshly created page has 0 rows.
        unsafe { (*node).data.size.rows = 0 };
        node
    }

    /// Destroy a node (removed from list already) and update byte accounting.
    /// Port of `destroyNode`.
    ///
    /// # Safety
    /// `node` must be removed from the list and unreferenced.
    pub(crate) unsafe fn destroy_node(&mut self, node: *mut Node) {
        let byte_len = unsafe { (*node).data.byte_len() };
        self.page_size -= byte_len;
        unsafe { self.pool.destroy_node(node) };
    }

    /// Change the byte budget immediately. Zero disables scrolling into history.
    pub fn set_max_bytes(&mut self, max: Option<usize>) {
        self.explicit_max_size = max.unwrap_or(usize::MAX);
        self.enforce_bytes();
        if max == Some(0) {
            self.viewport = Viewport::Active;
        }
        self.assert_integrity();
    }

    /// Change the physical history row limit independently of the byte budget.
    pub fn set_max_lines(&mut self, max: Option<usize>) {
        self.explicit_max_lines = max.unwrap_or(usize::MAX);
        self.enforce_lines();
        self.assert_integrity();
    }

    fn enforce_bytes(&mut self) {
        let max = self.max_size();
        if self.page_size > max {
            self.prune_history(|list| list.page_size > max);
        }
    }

    pub(super) fn enforce_lines(&mut self) {
        let max = self.max_lines().saturating_add(self.rows as usize);
        if self.total_rows > max {
            self.prune_history(|list| list.total_rows > max);
        }
    }

    /// Remove only complete historical pages. Reconcile cached offsets once
    /// after all tracked pins have reached their final destination.
    fn prune_history(&mut self, exceeded: impl Fn(&Self) -> bool) {
        let mut removed = 0;
        while self.total_rows > self.rows as usize && exceeded(self) {
            let first = self.pages.first;
            let rows = unsafe { (*first).data.size.rows as usize };
            if rows > self.total_rows - self.rows as usize {
                break;
            }
            for &p in &self.tracked_pins {
                unsafe {
                    if (*p).node == first {
                        (*p).garbage = true;
                    }
                }
            }
            self.erase_page(first);
            self.total_rows -= rows;
            removed += rows;
        }
        if removed > 0 {
            self.compression.mark();
            self.fixup_viewport(removed);
        }
    }

    // ---- grow ----

    /// Grow the active area by one row, pruning scrollback if the byte budget is
    /// exceeded. Returns `true` if a new/reused page was added (Zig returns the node;
    /// callers only need whether one was created). Port of `grow`.
    pub fn grow(&mut self) -> bool {
        self.grow_node().is_some()
    }

    /// Grow, returning the new/reused node pointer (internal). Port of `grow`.
    pub(crate) fn grow_node(&mut self) -> Option<*mut Node> {
        self.compression.mark();
        let last = self.pages.last;
        // Fast path: capacity in the last page.
        unsafe {
            if (*last).data.capacity.rows > (*last).data.size.rows {
                (*last).data.size.rows += 1;
                (*last).data.assert_integrity();
                self.total_rows += 1;
                self.enforce_lines();
                self.assert_integrity();
                return None;
            }
        }

        self.free_released();
        let cap = self.grow_capacity();

        // Prune path.
        if !self.pages.first.is_null()
            && self.pages.first != self.pages.last
            && self.page_size + crate::page::layout_total_size(cap).max(std_size())
                > self.max_size()
            && let Some(node) = self.grow_prune(cap, last)
        {
            self.enforce_bytes();
            self.enforce_lines();
            self.assert_integrity();
            return Some(node);
        }

        // Alloc path.
        let next = self.create_page(cap);
        unsafe {
            self.pages.append(next);
            (*next).data.size.rows = 1;
            (*next).data.assert_integrity();
        }
        self.total_rows += 1;
        self.enforce_bytes();
        self.enforce_lines();
        self.assert_integrity();
        Some(next)
    }

    /// The prune branch of grow; returns None (fell through) if pruning is impossible.
    fn grow_prune(&mut self, cap: Capacity, last: *mut Node) -> Option<*mut Node> {
        unsafe {
            let first = self.pages.pop_first();
            debug_assert!(first != last);
            let first_rows = (*first).data.size.rows as usize;
            self.total_rows -= first_rows;

            if self.total_rows + 1 < self.rows as usize {
                // Can't prune; undo.
                self.pages.prepend(first);
                self.total_rows += first_rows;
                return None;
            }

            // Update viewport cache.
            if self.viewport == Viewport::Pin
                && let Some(v) = self.viewport_offset_cache().as_mut()
            {
                if *v < first_rows {
                    self.viewport = Viewport::Top;
                } else {
                    *v -= first_rows;
                }
            }

            // Move tracked pins on the pruned page to the new first page top-left.
            let new_first = self.pages.first;
            for &p in &self.tracked_pins {
                if (*p).node != first {
                    continue;
                }
                (*p).node = new_first;
                (*p).y = 0;
                (*p).x = 0;
                (*p).garbage = true;
            }
            (*self.viewport_pin).garbage = false;

            // Rebuild with the requested layout. After a non-reflow shrink the
            // old capacity may be wider than the grid, even on a pooled page.
            if (*first).data.byte_len() > std_size()
                || crate::page::layout_total_size(cap) > (*first).data.byte_len()
            {
                self.destroy_node(first);
                return None;
            }
            (*first).data.reinit_with_capacity(cap);
            (*first).data.size.rows = 1;
            self.pages.insert_after(last, first);
            self.total_rows += 1;

            self.invalidate_node_layout(first);

            (*first).data.assert_integrity();
            Some(first)
        }
    }

    /// Grow the number of active rows by `n` (test helper). Port of `growRows`.
    pub fn grow_rows(&mut self, n: usize) {
        for _ in 0..n {
            self.grow();
        }
    }

    // ---- increaseCapacity ----

    /// Increase the capacity of `node` in the given dimension (or re-clone with the
    /// same capacity when `adjustment` is None, for rehash). The old node is
    /// destroyed; the new node is returned. Port of `increaseCapacity`.
    ///
    /// # Safety
    /// `node` must be a live node in this list.
    pub(crate) unsafe fn increase_capacity(
        &mut self,
        node: *mut Node,
        adjustment: Option<IncreaseCapacity>,
    ) -> Result<*mut Node, ()> {
        unsafe {
            let mut cap = (*node).data.capacity;
            if let Some(adj) = adjustment {
                cap = Self::grown_capacity(&(*node).data, cap, adj)?;
            }

            // Repacking bitmap allocations in row order can require more
            // words than the original allocation order (PageList.zig:5023).
            let new_node = loop {
                let new_node = self.create_page(cap);
                let page = &mut (*new_node).data;
                page.size = (*node).data.size;
                match page.clone_from(&(*node).data, 0, page.size.rows as usize) {
                    Ok(()) => break new_node,
                    Err(err) => {
                        self.destroy_node(new_node);
                        let dim = IncreaseCapacity::for_clone_error(err)
                            .expect("a new page cannot require a rehash");
                        cap = Self::grown_capacity(&(*node).data, cap, dim)?;
                    }
                }
            };
            (*new_node).data.dirty = (*node).data.dirty;

            // Fix up tracked pins.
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
            Ok(new_node)
        }
    }

    /// Double the exhausted dimension, then project its observed use across
    /// the full page with 25% headroom. A sparse first row must not cause
    /// unbounded growth, and the minimum growth must still fit the page.
    pub(crate) fn grown_capacity(
        page: &Page,
        mut cap: Capacity,
        dim: IncreaseCapacity,
    ) -> Result<Capacity, ()> {
        use crate::page::layout_total_size;
        use crate::page::size::MAX_PAGE_SIZE;

        let default = Capacity::new(0, 0);
        let old = cap;
        let grew = match dim {
            IncreaseCapacity::Styles => grow_u16(&mut cap.styles, default.styles),
            IncreaseCapacity::HyperlinkBytes => {
                grow_u16(&mut cap.hyperlink_bytes, default.hyperlink_bytes)
            }
            IncreaseCapacity::HyperlinkCells => {
                grow_u16(&mut cap.hyperlink_cells, default.hyperlink_cells)
            }
            IncreaseCapacity::GraphemeBytes => {
                grow_u32(&mut cap.grapheme_bytes, default.grapheme_bytes)
            }
            IncreaseCapacity::StringBytes => grow_u32(&mut cap.string_bytes, default.string_bytes),
        };
        if !grew || layout_total_size(cap) > MAX_PAGE_SIZE {
            return Err(());
        }
        if page.size.rows == 0 {
            return Ok(cap);
        }

        let usage = page.usage();
        let std = Capacity::std();
        let rows = cap.rows as usize;
        let project = |used: usize, base: usize| {
            let density = used as u64 * rows as u64 / u64::from(page.size.rows);
            (density + density / 4).min(base as u64 * 32)
        };
        let mut projected = cap;
        match dim {
            IncreaseCapacity::Styles => {
                let n = project(usage.styles.used, old.styles.max(std.styles) as usize);
                projected.styles = cap.styles.max(u16::try_from(n).unwrap_or(u16::MAX));
            }
            IncreaseCapacity::GraphemeBytes => {
                let n = project(
                    usage.grapheme_bytes.used,
                    old.grapheme_bytes.max(std.grapheme_bytes) as usize,
                );
                projected.grapheme_bytes =
                    cap.grapheme_bytes.max(u32::try_from(n).unwrap_or(u32::MAX));
            }
            IncreaseCapacity::HyperlinkBytes => {
                let n = project(
                    Page::hyperlink_bytes_for_count(usage.hyperlink_set.used),
                    (old.hyperlink_bytes as usize).max(Page::hyperlink_bytes_for_count(rows)),
                );
                projected.hyperlink_bytes = cap
                    .hyperlink_bytes
                    .max(u16::try_from(n).unwrap_or(u16::MAX));
            }
            IncreaseCapacity::HyperlinkCells => {
                let n = project(
                    usage.hyperlink_map.used,
                    (old.hyperlink_cells as usize).max(rows),
                );
                projected.hyperlink_cells = cap
                    .hyperlink_cells
                    .max(u16::try_from(n).unwrap_or(u16::MAX));
            }
            IncreaseCapacity::StringBytes => {
                let n = project(
                    usage.string_bytes.used,
                    (old.string_bytes as usize).max(rows * 64),
                );
                projected.string_bytes = cap.string_bytes.max(u32::try_from(n).unwrap_or(u32::MAX));
            }
        }
        if projected != cap && layout_total_size(projected) <= MAX_PAGE_SIZE {
            return Ok(projected);
        }
        Ok(cap)
    }

    // ---- scroll ----

    /// Scroll the viewport. Port of `scroll`.
    pub fn scroll(&mut self, behavior: Scroll) {
        self.compression.restart();
        if self.explicit_max_size == 0 {
            self.viewport = Viewport::Active;
            self.assert_integrity();
            return;
        }
        match behavior {
            Scroll::Active => self.viewport = Viewport::Active,
            Scroll::Top => self.viewport = Viewport::Top,
            Scroll::Pin(p) => {
                // The pin may come from anywhere, and the viewport follows it from here on.
                let Some(p) = self.find_pin(p) else {
                    return;
                };
                if self.pin_is_active(p) {
                    self.viewport = Viewport::Active;
                } else if self.pin_is_top(p) {
                    self.viewport = Viewport::Top;
                } else {
                    unsafe { *self.viewport_pin = p };
                    self.viewport = Viewport::Pin;
                    self.invalidate_viewport_offset();
                }
            }
            Scroll::Row(n) => self.scroll_row(n),
            Scroll::DeltaPrompt(n) => self.scroll_prompt(n),
            Scroll::DeltaRow(n) => self.scroll_delta_row(n),
        }
        self.assert_integrity();
    }

    fn scroll_row(&mut self, n: usize) {
        if n == 0 {
            self.viewport = Viewport::Top;
            return;
        }
        if n >= self.total_rows - self.rows as usize {
            self.viewport = Viewport::Active;
            return;
        }
        if self.viewport == Viewport::Pin
            && let Some(v) = self.viewport_offset_cache_copy()
        {
            let delta = n as isize - v as isize;
            self.scroll_delta_row(delta);
            return;
        }
        self.viewport_offset_cache_set(Some(n));
        self.viewport = Viewport::Pin;

        let midpoint = self.total_rows / 2;
        if n < midpoint {
            let mut node = self.pages.first;
            let mut rem = n;
            while !node.is_null() {
                let nrows = unsafe { (*node).data.size.rows } as usize;
                if rem < nrows {
                    unsafe { *self.viewport_pin = Pin::with(node, rem as CellCountInt, 0) };
                    return;
                }
                rem -= nrows;
                node = unsafe { (*node).next };
            }
        } else {
            let mut node = self.pages.last;
            let mut rem = self.total_rows - n;
            while !node.is_null() {
                let nrows = unsafe { (*node).data.size.rows } as usize;
                if rem <= nrows {
                    unsafe {
                        *self.viewport_pin = Pin::with(node, (nrows - rem) as CellCountInt, 0)
                    };
                    return;
                }
                rem -= nrows;
                node = unsafe { (*node).prev };
            }
        }
        self.viewport = Viewport::Active;
    }

    fn scroll_delta_row(&mut self, n: isize) {
        // The magnitude of a negative delta is taken with `unsigned_abs()`, not
        // `n.unsigned_abs()`: negating `isize::MIN` overflows (a panic in
        // overflow-checked builds, a wrap in release). Port of upstream
        // `c753fe4a4` (`@abs` for the minimum row scroll delta).
        // Fast paths keyed on current viewport.
        match self.viewport {
            Viewport::Top => {
                if n <= 0 {
                    return;
                }
            }
            Viewport::Active => {
                if n >= 0 {
                    return;
                }
            }
            Viewport::Pin => {
                use std::cmp::Ordering;
                match n.cmp(&0) {
                    Ordering::Equal => return,
                    Ordering::Less => {
                        let up = unsafe { (*self.viewport_pin).up_overflow(n.unsigned_abs()) };
                        match up {
                            Overflow::Offset(new_pin) => {
                                unsafe { *self.viewport_pin = new_pin };
                                if let Some(v) = self.viewport_offset_cache().as_mut() {
                                    *v -= n.unsigned_abs();
                                }
                                return;
                            }
                            Overflow::Overflow { .. } => {
                                self.viewport = Viewport::Top;
                                return;
                            }
                        }
                    }
                    Ordering::Greater => {
                        let down = unsafe { (*self.viewport_pin).down_overflow(n as usize) };
                        match down {
                            Overflow::Offset(new_pin) => {
                                if self.pin_is_active(new_pin) {
                                    self.viewport = Viewport::Active;
                                } else {
                                    unsafe { *self.viewport_pin = new_pin };
                                    if let Some(v) = self.viewport_offset_cache().as_mut() {
                                        *v += n as usize;
                                    }
                                }
                                return;
                            }
                            Overflow::Overflow { .. } => {
                                self.viewport = Viewport::Active;
                                return;
                            }
                        }
                    }
                }
            }
        }

        // Slow path.
        let top = self.get_top_left(Tag::Viewport);
        let p = if n < 0 {
            match unsafe { top.up_overflow(n.unsigned_abs()) } {
                Overflow::Offset(v) => v,
                Overflow::Overflow { end, .. } => end,
            }
        } else {
            match unsafe { top.down_overflow(n as usize) } {
                Overflow::Offset(v) => v,
                Overflow::Overflow { end, .. } => end,
            }
        };

        if self.pin_is_active(p) {
            self.viewport = Viewport::Active;
            return;
        }
        if self.pin_is_top(p) {
            self.viewport = Viewport::Top;
            return;
        }
        unsafe { *self.viewport_pin = p };
        self.viewport = Viewport::Pin;
        self.invalidate_viewport_offset();
    }

    /// Jump the viewport by `delta` prompts. Port of `scrollPrompt`.
    fn scroll_prompt(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        let mut delta_rem = delta.unsigned_abs();

        let start_pin = {
            let tl = self.get_top_left(Tag::Viewport);
            if delta <= 0 {
                match unsafe { tl.up(1) } {
                    Some(p) => p,
                    None => return,
                }
            } else {
                let mut adjusted = match unsafe { tl.down(1) } {
                    Some(p) => p,
                    None => return,
                };
                let tl_prompt = unsafe { (*tl.row_and_cell().0).semantic_prompt() };
                if tl_prompt != crate::page::SemanticPrompt::None {
                    loop {
                        let sp = unsafe { (*adjusted.row_and_cell().0).semantic_prompt() };
                        if sp != crate::page::SemanticPrompt::PromptContinuation {
                            break;
                        }
                        adjusted = match unsafe { adjusted.down(1) } {
                            Some(p) => p,
                            None => break,
                        };
                    }
                }
                adjusted
            }
        };

        let dir = if delta > 0 {
            Direction::RightDown
        } else {
            Direction::LeftUp
        };
        let mut prompt_pin: Option<Pin> = None;
        let mut it = PromptIterator::new(start_pin, dir, None);
        while let Some(next) = unsafe { it.next() } {
            prompt_pin = Some(next);
            delta_rem -= 1;
            if delta_rem == 0 {
                break;
            }
        }

        if let Some(p) = prompt_pin {
            if self.pin_is_active(p) {
                self.viewport = Viewport::Active;
            } else {
                unsafe { *self.viewport_pin = p };
                self.viewport = Viewport::Pin;
                self.invalidate_viewport_offset();
            }
        }
    }

    /// Clear the screen by scrolling written content into scrollback. Port of
    /// `scrollClear`.
    pub fn scroll_clear(&mut self) {
        let non_empty = {
            let mut page = self.pages.last;
            let mut n = 0usize;

            'outer: loop {
                unsafe {
                    let size_rows = (*page).data.size.rows as usize;
                    for i in 0..size_rows {
                        let rev_i = size_rows - i - 1;
                        let row = (*page).data.get_row(rev_i);
                        if !(*row).blank()
                            && !crate::page::Cell::is_empty_all(&*(*page).data.get_cells(row))
                        {
                            break 'outer self.rows as usize - n;
                        }
                        n += 1;
                        if n > self.rows as usize {
                            break 'outer 0;
                        }
                    }
                    page = (*page).prev;
                    if page.is_null() {
                        break 'outer 0;
                    }
                }
            }
        };
        for _ in 0..non_empty {
            self.grow();
        }
        self.assert_integrity();
    }

    // ---- getCell / dirty helpers ----

    /// The cell at `pt`, or None if out of bounds. Port of `getCell`.
    pub fn get_cell(&self, pt: Point) -> Option<Cell<'_>> {
        let p = self.pin(pt)?;
        let (row, cell) = unsafe { (*p.node).data.get_row_and_cell(p.x as usize, p.y as usize) };
        Some(Cell {
            pages: PhantomData,
            node: p.node,
            row,
            cell,
            row_idx: p.y,
            col_idx: p.x,
        })
    }

    /// True if the point is dirty (test helper). Port of `isDirty`.
    pub fn is_dirty(&self, pt: Point) -> bool {
        self.get_cell(pt).unwrap().is_dirty()
    }

    /// The scrollbar state. Port of `scrollbar`.
    pub fn scrollbar(&mut self) -> Scrollbar {
        if self.explicit_max_size == 0 {
            return Scrollbar {
                total: self.rows as usize,
                offset: 0,
                len: self.rows as usize,
            };
        }
        Scrollbar {
            total: self.total_rows,
            offset: self.viewport_row_offset(),
            len: self.rows as usize,
        }
    }

    /// Mark the point's row dirty (test helper). Port of `markDirty`.
    pub fn mark_dirty(&mut self, pt: Point) {
        let p = self.pin(pt).unwrap();
        unsafe { (*p.row_and_cell().0).set_dirty(true) };
    }

    /// Clear all dirty bits (test helper). Port of `clearDirty`.
    pub fn clear_dirty(&mut self) {
        let mut node = self.pages.first;
        while !node.is_null() {
            unsafe {
                (*node).data.dirty = false;
                let rows = (*node).data.size.rows as usize;
                for y in 0..rows {
                    (*(*node).data.get_row(y)).set_dirty(false);
                }
                node = (*node).next;
            }
        }
    }

    /// Mark every page and every row dirty (the inverse of [`clear_dirty`]),
    /// forcing the renderer's next incremental snapshot to repaint the whole
    /// screen. Used when something invisible to per-cell mutation changes the
    /// rendered output — e.g. a live palette / theme swap.
    pub fn mark_all_dirty(&mut self) {
        let mut node = self.pages.first;
        while !node.is_null() {
            unsafe {
                (*node).data.dirty = true;
                let rows = (*node).data.size.rows as usize;
                for y in 0..rows {
                    (*(*node).data.get_row(y)).set_dirty(true);
                }
                node = (*node).next;
            }
        }
    }

    /// Clear every page's page-level dirty flag, leaving per-row dirty bits
    /// untouched. Used by the renderer snapshot's incremental capture path
    /// after it has consumed the page dirty state (upstream `render.zig`'s
    /// `update` clears each observed page's dirty flag as it goes; this is the
    /// same net effect over the tiny page count).
    pub(crate) fn clear_page_dirty(&mut self) {
        let mut node = self.pages.first;
        while !node.is_null() {
            unsafe {
                (*node).data.dirty = false;
                node = (*node).next;
            }
        }
    }

    // ---- semantic-content highlighting ----

    /// Build an untracked highlight for the semantic content (`.prompt`/`.input`/`.output`)
    /// within the command zone containing the prompt row at `at`. Returns `None` when there is
    /// no content of the requested kind. Port of `highlightSemanticContent`.
    ///
    /// `at` must be a prompt row (asserted). The zone runs from `at` to the last cell of the row
    /// just before the next prompt, or to the end of the screen if there is no further prompt.
    ///
    /// Consumers (not in this chunk): `Screen.selectOutput` and the search/renderer pipeline —
    /// see `docs/analysis/highlight.md`.
    pub fn highlight_semantic_content(
        &self,
        at: Pin,
        content: SemanticContent,
    ) -> Option<Untracked> {
        // Performance note (from Zig): this could be a single forward pass. Semantic-content
        // ops aren't the fast path, so clarity wins.

        // Bound the zone: from `at` to just before the next prompt, else end of screen.
        let end: Pin = {
            let mut it = PromptIterator::new(at, Direction::RightDown, None);
            // Safety assertion: our starting point is a prompt row, so the first returned
            // prompt is ourselves.
            let first = unsafe { it.next() };
            debug_assert_eq!(first.map(|p| p.y), Some(at.y));

            match unsafe { it.next() } {
                Some(next) => {
                    // End is the last cell of the row just before the next prompt.
                    match unsafe { next.up(1) } {
                        Some(mut prev) => {
                            prev.x = unsafe { (*prev.node).data.size.cols } - 1;
                            prev
                        }
                        // No row above the next prompt: fall through to end-of-screen.
                        None => self.get_bottom_right(Tag::Screen)?,
                    }
                }
                // No further prompt: the zone ends at the end of the screen.
                None => self.get_bottom_right(Tag::Screen)?,
            }
        };

        match content {
            // For the prompt, select all the way up to command output, including input lines.
            SemanticContent::Prompt => {
                let mut result = Untracked {
                    start: at.left(at.x as usize),
                    end: at,
                };
                let mut it = unsafe { at.cell_iterator(Direction::RightDown, Some(end)) };
                while let Some(p) = unsafe { it.next() } {
                    let sc = unsafe { (*p.row_and_cell().1).semantic_content() };
                    match sc {
                        SemanticContent::Prompt | SemanticContent::Input => result.end = p,
                        SemanticContent::Output => break,
                    }
                }
                Some(result)
            }

            // For input, include the start of input to the end of input; prompts in the middle
            // (continuation prompts) are skipped.
            SemanticContent::Input => {
                let mut it = unsafe { at.cell_iterator(Direction::RightDown, Some(end)) };

                // Find the start.
                let mut result = 'find_start: {
                    while let Some(p) = unsafe { it.next() } {
                        let sc = unsafe { (*p.row_and_cell().1).semantic_content() };
                        match sc {
                            SemanticContent::Prompt => {}
                            SemanticContent::Input => {
                                break 'find_start Untracked { start: p, end: p };
                            }
                            SemanticContent::Output => return None,
                        }
                    }
                    // No input found.
                    return None;
                };

                // Find the end.
                while let Some(p) = unsafe { it.next() } {
                    let sc = unsafe { (*p.row_and_cell().1).semantic_content() };
                    match sc {
                        // Prompts can be nested in our input for continuation.
                        SemanticContent::Prompt => {}
                        // Output means we're done.
                        SemanticContent::Output => break,
                        SemanticContent::Input => result.end = p,
                    }
                }
                Some(result)
            }

            SemanticContent::Output => {
                let mut it = unsafe { at.cell_iterator(Direction::RightDown, Some(end)) };

                // Find the start.
                let mut result = 'find_start: {
                    while let Some(p) = unsafe { it.next() } {
                        let cell = unsafe { *p.row_and_cell().1 };
                        match cell.semantic_content() {
                            SemanticContent::Prompt | SemanticContent::Input => {}
                            SemanticContent::Output => {
                                // Skip empty cells: they default to .output but aren't real output.
                                if !cell.has_text() {
                                    continue;
                                }
                                break 'find_start Untracked { start: p, end: p };
                            }
                        }
                    }
                    // No output found.
                    return None;
                };

                // Find the end.
                while let Some(p) = unsafe { it.next() } {
                    let cell = unsafe { *p.row_and_cell().1 };
                    match cell.semantic_content() {
                        SemanticContent::Prompt | SemanticContent::Input => break,
                        // Only extend to cells with actual text.
                        SemanticContent::Output => {
                            if cell.has_text() {
                                result.end = p;
                            }
                        }
                    }
                }
                Some(result)
            }
        }
    }
}

/// Iterates the first row of each prompt. Port of `PromptIterator`.
///
/// A continuation row with no prompt before it counts as the start of a prompt,
/// because the scrollback limit can remove the real start.
pub(crate) struct PromptIterator {
    /// Where to look next.
    current: Option<Pin>,
    /// The last row to look at.
    limit: Option<Pin>,
    direction: Direction,
}

impl PromptIterator {
    pub(crate) fn new(start: Pin, direction: Direction, limit: Option<Pin>) -> Self {
        PromptIterator {
            current: Some(start),
            limit,
            direction,
        }
    }

    fn at_limit(&self, p: Pin) -> bool {
        self.limit.is_some_and(|limit| limit.eql(p))
    }

    /// # Safety
    /// Node chain live.
    pub(crate) unsafe fn next(&mut self) -> Option<Pin> {
        unsafe {
            match self.direction {
                Direction::LeftUp => self.next_left_up(),
                Direction::RightDown => self.next_right_down(),
            }
        }
    }

    /// Port of `nextRightDown`.
    unsafe fn next_right_down(&mut self) -> Option<Pin> {
        use crate::page::SemanticPrompt::{None as NotPrompt, PromptContinuation};
        let mut current = self.current.take();
        while let Some(p) = current {
            // SAFETY: live per the caller, as are the pins derived from `p`.
            unsafe {
                if (*p.row_and_cell().0).semantic_prompt() != NotPrompt {
                    if self.at_limit(p) {
                        return Some(p.left(p.x as usize));
                    }
                    // Skip the continuation rows of this prompt.
                    let mut end = p;
                    while let Some(next) = end.down(1) {
                        if (*next.row_and_cell().0).semantic_prompt() != PromptContinuation {
                            self.current = Some(next);
                            break;
                        }
                        if self.at_limit(next) {
                            break;
                        }
                        end = next;
                    }
                    return Some(p.left(p.x as usize));
                }
                if self.at_limit(p) {
                    break;
                }
                current = p.down(1);
            }
        }
        None
    }

    /// Port of `nextLeftUp`.
    unsafe fn next_left_up(&mut self) -> Option<Pin> {
        use crate::page::SemanticPrompt::{None as NotPrompt, Prompt, PromptContinuation};
        let mut current = self.current.take();
        while let Some(p) = current {
            // SAFETY: live per the caller, as are the pins derived from `p`.
            unsafe {
                let at_limit = self.at_limit(p);
                match (*p.row_and_cell().0).semantic_prompt() {
                    NotPrompt if at_limit => break,
                    NotPrompt => {}
                    Prompt => {
                        self.current = if at_limit { None } else { p.up(1) };
                        return Some(p.left(p.x as usize));
                    }
                    PromptContinuation => {
                        // Look for the start of the prompt, or a row that isn't
                        // part of one.
                        let mut end = p;
                        while !at_limit && let Some(prior) = end.up(1) {
                            if self.at_limit(prior) {
                                break;
                            }
                            match (*prior.row_and_cell().0).semantic_prompt() {
                                NotPrompt => {
                                    self.current = Some(prior);
                                    return Some(end.left(end.x as usize));
                                }
                                Prompt => {
                                    self.current = prior.up(1);
                                    return Some(prior.left(prior.x as usize));
                                }
                                PromptContinuation => end = prior,
                            }
                        }
                        // No rows are left, probably because the scrollback was
                        // trimmed.
                        return Some(p.left(p.x as usize));
                    }
                }
                current = p.up(1);
            }
        }
        None
    }
}

#[cfg(test)]
mod prompt_iterator_tests {
    use super::*;
    use crate::page::SemanticPrompt::{Prompt, PromptContinuation};

    /// The screen rows that iterating from `start` to `limit` returns.
    fn rows(
        marks: &[(usize, crate::page::SemanticPrompt)],
        direction: Direction,
        start: u32,
        limit: u32,
    ) -> Vec<u32> {
        let list = PageList::init(2, 20, Some(0));
        let pin = |y| list.pin(Point::screen(0, y)).unwrap();
        // SAFETY: the pins are live for as long as the list.
        unsafe {
            for &(y, mark) in marks {
                (*pin(y as u32).row_and_cell().0).set_semantic_prompt(mark);
            }
            let mut it = PromptIterator::new(pin(start), direction, Some(pin(limit)));
            std::iter::from_fn(|| it.next())
                .map(|p| list.point_from_pin(Tag::Screen, p).unwrap().coord.y)
                .collect()
        }
    }

    // The last row is a continuation with rows that aren't prompts before it.
    const MARKS: [(usize, crate::page::SemanticPrompt); 5] = [
        (3, Prompt),
        (6, Prompt),
        (7, PromptContinuation),
        (8, PromptContinuation),
        (12, PromptContinuation),
    ];

    // Port of "PageList promptIterator left_up" and "right_down".
    #[test]
    fn both_directions() {
        assert_eq!(rows(&MARKS, Direction::LeftUp, 19, 0), [12, 6, 3]);
        assert_eq!(rows(&MARKS, Direction::RightDown, 0, 19), [3, 6, 12]);
    }

    // Port of "PageList promptIterator right_down continuation at start".
    #[test]
    fn right_down_continuation_at_start() {
        let marks = [
            (0, PromptContinuation),
            (1, PromptContinuation),
            (5, Prompt),
        ];
        assert_eq!(rows(&marks, Direction::RightDown, 0, 19), [0, 5]);
    }

    // Port of "PageList promptIterator right_down with prompt before continuation".
    #[test]
    fn right_down_from_a_continuation() {
        let marks = [
            (2, Prompt),
            (3, PromptContinuation),
            (4, PromptContinuation),
        ];
        assert_eq!(rows(&marks, Direction::RightDown, 3, 19), [3]);
    }

    // Port of "PageList promptIterator right_down limit inclusive" and
    // "left_up limit inclusive".
    #[test]
    fn limit_is_inclusive() {
        let marks = [(5, Prompt), (10, Prompt)];
        assert_eq!(rows(&marks, Direction::RightDown, 0, 5), [5]);
        assert_eq!(rows(&marks, Direction::LeftUp, 15, 10), [10]);
    }
}

/// Grow a u16 capacity dimension: from zero, jump to `default` (doubling zero
/// stays zero, as in upstream `8307349ec`); otherwise double,
/// clamping at max. Returns false only if already maxed. Port of the growth
/// logic in `increaseCapacity`.
fn grow_u16(field: &mut u16, default: u16) -> bool {
    let old = *field;
    if old == 0 {
        *field = default;
        return true;
    }
    let new = match old.checked_mul(2) {
        Some(v) => v,
        None => {
            if old < u16::MAX {
                u16::MAX
            } else {
                return false;
            }
        }
    };
    *field = new;
    true
}

/// Grow a u32 capacity dimension. Zero → `default`, else double-and-clamp.
/// See [`grow_u16`].
fn grow_u32(field: &mut u32, default: u32) -> bool {
    let old = *field;
    if old == 0 {
        *field = default;
        return true;
    }
    let new = match old.checked_mul(2) {
        Some(v) => v,
        None => {
            if old < u32::MAX {
                u32::MAX
            } else {
                return false;
            }
        }
    };
    *field = new;
    true
}

#[cfg(test)]
mod grow_tests {
    use super::{grow_u16, grow_u32};
    use crate::page::Capacity;

    // Regression for upstream 8307349ec: growth from a zero dimension must
    // jump to the standard default, not double (0*2 == 0 "succeeds" without
    // growing → caller retry loops spin forever / drop data). The defaults
    // are exactly `Capacity::new(0, 0)`'s field values.
    #[test]
    fn grow_from_zero_jumps_to_default() {
        let d = Capacity::new(0, 0);

        let mut styles: u16 = 0;
        assert!(grow_u16(&mut styles, d.styles));
        assert_eq!(styles, d.styles);
        assert!(styles > 0);

        let mut hyperlink: u16 = 0;
        assert!(grow_u16(&mut hyperlink, d.hyperlink_bytes));
        assert_eq!(hyperlink, d.hyperlink_bytes);
        assert!(hyperlink > 0);

        let mut grapheme: u32 = 0;
        assert!(grow_u32(&mut grapheme, d.grapheme_bytes));
        assert_eq!(grapheme, d.grapheme_bytes);
        assert!(grapheme > 0);

        let mut string: u32 = 0;
        assert!(grow_u32(&mut string, d.string_bytes));
        assert_eq!(string, d.string_bytes);
        assert!(string > 0);
    }

    // Non-zero dimensions still double, and clamp at max (returning false only
    // when already maxed) — the growth contract preserved from before the fix.
    #[test]
    fn grow_from_nonzero_doubles_and_clamps() {
        let mut v: u16 = 16;
        assert!(grow_u16(&mut v, 999));
        assert_eq!(v, 32);

        // Clamp: doubling would overflow u16 but we're below MAX → jump to MAX.
        let mut near: u16 = 40000;
        assert!(grow_u16(&mut near, 999));
        assert_eq!(near, u16::MAX);

        // Already at MAX → no growth possible.
        let mut maxed: u16 = u16::MAX;
        assert!(!grow_u16(&mut maxed, 999));
        assert_eq!(maxed, u16::MAX);

        let mut w: u32 = 100;
        assert!(grow_u32(&mut w, 999));
        assert_eq!(w, 200);
        let mut maxed32: u32 = u32::MAX;
        assert!(!grow_u32(&mut maxed32, 999));
    }
}
