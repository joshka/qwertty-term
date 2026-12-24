//! [`ActiveSearch`] — search within the mutable active area. Port of
//! `src/terminal/search/active.zig` (Ghostty 1.1.0).
//!
//! The active area is the only mutable part of a `PageList`, so it must be repeatedly
//! re-searched as its contents change. This specializes in that: copying the active-area
//! text into a forward sliding window on each `update`, then iterating matches with `next`.

// `next()` named for parity with Zig; deliberately not an `Iterator` impl.
#![allow(clippy::should_implement_trait)]

use crate::highlight::Flattened;
use crate::pagelist::{Node, PageList};

use super::sliding_window::{Direction, SlidingWindow};

/// Searches for a substring within the active area of a [`PageList`]. Port of `ActiveSearch`.
pub struct ActiveSearch {
    window: SlidingWindow,
    /// The wrapped pages above the active area that are in the window, with their serials.
    overlap: Vec<(*mut Node, u64)>,
}

impl ActiveSearch {
    /// Initialize an active-area search for `needle`. Port of `ActiveSearch.init`.
    ///
    /// Uses a forward search: the active area is small so results are instant anyway, and
    /// this skips the reversal work.
    pub fn init(needle: &[u8]) -> ActiveSearch {
        ActiveSearch {
            window: SlidingWindow::init(Direction::Forward, needle),
            overlap: Vec::new(),
        }
    }

    /// Update the window to reflect the current active area. Port of `ActiveSearch.update`.
    ///
    /// Copies the necessary page text so the caller can drop the PageList lock immediately;
    /// it does not perform the search itself.
    ///
    /// Returns the first (reverse-order) node covered, so a history search can overlap and
    /// continue from there. This node CAN be mutable, so the history search should leave out every
    /// match that touches it. `None` means that the needle is empty.
    ///
    /// # Safety
    /// `list` must be safe to read for the duration of this call.
    pub(crate) fn update(&mut self, list: &PageList) -> Option<*mut Node> {
        self.window.clear_and_retain_capacity();
        self.overlap.clear();

        // An empty needle represents an inactive search and has no overlap or
        // history to load. Port of upstream 5bc6588e4.
        if self.window.needle().is_empty() {
            return None;
        }

        // Find the pages that cover the active area, walking from the last page backward.
        let mut rem: usize = list.rows() as usize;
        let mut node = list.last_node();
        let mut nodes = Vec::with_capacity(2);
        while !node.is_null() {
            nodes.push(node);

            // SAFETY: the caller lets us read the list, so its pages are live.
            let page_rows = unsafe { (*node).data.size.rows } as usize;
            if rem <= page_rows {
                break;
            }
            rem -= page_rows;
            node = unsafe { (*node).prev };
        }

        // Not upstream, which adds these newest first, and the pages above them last. The window
        // reads forward, so that joins the pages in the wrong order.
        let first = nodes.last().copied()?;
        // SAFETY: as above.
        nodes.extend(unsafe { wrapped_pages_above(first, self.window.needle().len()) });
        for &node in nodes.iter().rev() {
            if node == first {
                self.overlap = self.window.pages().collect();
            }
            self.window.append(node);
        }
        Some(first)
    }

    /// The needle this search is using.
    pub fn needle(&self) -> &[u8] {
        self.window.needle()
    }

    /// Find the next match in the active area, or `None` when exhausted. Port of
    /// `ActiveSearch.next`.
    ///
    /// Not upstream: a match must touch a page of the active area. Upstream also returns the ones
    /// that end above it, which the history search finds again.
    pub fn next(&mut self) -> Option<Flattened> {
        loop {
            let hl = self.window.next()?;
            if !hl.ends_on(&self.overlap) {
                return Some(hl);
            }
        }
    }
}

/// The pages above `node` that a match touching `node` can start on, newest first. They all end in
/// a wrapped row, as a match doesn't cross a line break.
///
/// # Safety
/// `node` and the pages above it must be live.
pub(super) unsafe fn wrapped_pages_above(node: *mut Node, needle_len: usize) -> Vec<*mut Node> {
    let mut pages = Vec::new();
    // Each row of a wrapped line has at least one byte.
    let mut rows = 0;
    // SAFETY: the pages are live, and so are their last rows.
    unsafe {
        let mut node = (*node).prev;
        while !node.is_null() && rows + 1 < needle_len {
            let page = (*node).preserved_page();
            let page_rows = usize::from(page.size.rows);
            if !(*page.get_row(page_rows - 1)).wrap() {
                break;
            }
            pages.push(node);
            rows += page_rows;
            node = (*node).prev;
        }
    }
    pages
}

#[cfg(test)]
mod tests;
