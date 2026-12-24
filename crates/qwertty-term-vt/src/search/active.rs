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
}

impl ActiveSearch {
    /// Initialize an active-area search for `needle`. Port of `ActiveSearch.init`.
    ///
    /// Uses a forward search: the active area is small so results are instant anyway, and
    /// this skips the reversal work.
    pub fn init(needle: &[u8]) -> ActiveSearch {
        ActiveSearch {
            window: SlidingWindow::init(Direction::Forward, needle),
        }
    }

    /// Update the window to reflect the current active area. Port of `ActiveSearch.update`.
    ///
    /// Copies the necessary page text so the caller can drop the PageList lock immediately;
    /// it does not perform the search itself.
    ///
    /// Returns the first (reverse-order) node covered, so a history search can overlap and
    /// continue from there. This node CAN be mutable, so the history search should prune the
    /// matches that start in it. `None` means the active area
    /// covers the entire PageList.
    ///
    /// # Safety
    /// `list` must be safe to read for the duration of this call.
    pub(crate) fn update(&mut self, list: &PageList) -> Option<*mut Node> {
        self.window.clear_and_retain_capacity();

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

        // Not upstream, which adds these newest first and then the page above for overlap. The
        // window reads forward, so that joins the pages in the wrong order, and it finds every
        // match in the overlap a second time in the history. The history search already finds the
        // matches that start above these pages.
        for &node in nodes.iter().rev() {
            self.window.append(node);
        }

        nodes.last().copied()
    }

    /// The needle this search is using.
    pub fn needle(&self) -> &[u8] {
        self.window.needle()
    }

    /// Find the next match in the active area, or `None` when exhausted. Port of
    /// `ActiveSearch.next`.
    pub fn next(&mut self) -> Option<Flattened> {
        self.window.next()
    }
}

#[cfg(test)]
mod tests;
