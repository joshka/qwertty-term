//! [`ViewportSearch`] — search within the viewport with change detection. Port of
//! `src/terminal/search/viewport.zig` (Ghostty 1.1.0).
//!
//! The viewport is the part of the search the user actively sees, so it is more efficient to
//! re-search just the viewport than to store all-screen results. A `Fingerprint` of its pages
//! detects when the viewport moves so `update` only re-searches when necessary. Note this
//! searches all pages the viewport covers, so it can include extra matches outside the
//! viewport if they live in the same page.

// `next()` named for parity with Zig; deliberately not an `Iterator` impl.
#![allow(clippy::should_implement_trait)]

use crate::highlight::Flattened;
use crate::pagelist::{Direction as PageDirection, Node, PageList};
use crate::point::Tag;

use super::sliding_window::{Direction, SlidingWindow};

/// Searches for a substring within the viewport of a [`PageList`]. Port of `ViewportSearch`.
pub struct ViewportSearch {
    window: SlidingWindow,
    fingerprint: Fingerprint,

    /// The pages outside the viewport that the last search read, going away from it. Matches can
    /// start or end there, so a change to these also means searching again. Upstream only checks
    /// the viewport's own pages, and then returns matches on freed ones.
    before: Vec<(*mut Node, u64)>,
    after: Vec<(*mut Node, u64)>,

    /// If `None`, active dirty tracking is disabled and we always re-search when the viewport
    /// overlaps the active area. If `Some`, we only re-search when the active area is dirty;
    /// dirty marking is up to the caller.
    pub active_dirty: Option<bool>,
}

impl ViewportSearch {
    /// Initialize a viewport search for `needle`. Port of `ViewportSearch.init`.
    ///
    /// Forward search: the viewport is small so results are instant and this skips reversal.
    pub fn init(needle: &[u8]) -> ViewportSearch {
        ViewportSearch {
            window: SlidingWindow::init(Direction::Forward, needle),
            fingerprint: Fingerprint::default(),
            before: Vec::new(),
            after: Vec::new(),
            active_dirty: None,
        }
    }

    /// Reset the fingerprint and window so the next `update` always re-searches. Port of
    /// `ViewportSearch.reset`.
    pub fn reset(&mut self) {
        self.fingerprint.0.clear();
        self.window.clear_and_retain_capacity();
    }

    /// The needle this search is using. Port of `ViewportSearch.needle`.
    pub fn needle(&self) -> &[u8] {
        debug_assert!(self.window.direction() == Direction::Forward);
        self.window.needle()
    }

    /// Update the window to reflect the current viewport, doing nothing if unchanged. Returns
    /// `true` if a re-search is needed, `false` if the viewport is unchanged. Port of
    /// `ViewportSearch.update`.
    ///
    /// # Safety
    /// `list` must be safe to read throughout this call.
    pub fn update(&mut self, list: &PageList) -> bool {
        if !self.fingerprint.update(list) && !self.neighbors_changed() {
            // Determine if we must check active-area overlap.
            let check_active = match self.active_dirty {
                None => true,
                Some(false) => false,
                Some(true) => {
                    self.active_dirty = Some(false);
                    true
                }
            };

            let mut overlaps_active = false;
            if check_active {
                // If the viewport contains the active area (mutable), always re-search.
                let active_tl = list.get_top_left(Tag::Active);
                let active_br = list.get_bottom_right(Tag::Active).unwrap();
                overlaps_active = self
                    .fingerprint
                    .0
                    .iter()
                    .any(|&(node, _)| node == active_tl.node || node == active_br.node);
            }

            if !overlaps_active {
                return false;
            }
        }

        // If the active area was marked dirty, we always unset it since we're re-searching.
        if self.active_dirty.is_some() {
            self.active_dirty = Some(false);
        }

        self.window.clear_and_retain_capacity();
        self.before.clear();
        self.after.clear();

        let overlap_len = self.window.needle().len().saturating_sub(1);
        let nodes = &self.fingerprint.0;

        // Soft-wrapped pages before the viewport, to cover a match that ends in it.
        // SAFETY (this function): the fingerprint's nodes were just read from the live list.
        let mut node = unsafe { (*nodes[0].0).prev };
        let mut added = 0;
        while !node.is_null() {
            let Some(result) = self.window.append_if_wrapped(node) else {
                break;
            };
            self.before.push((node, unsafe { (*node).serial }));
            added += result.content_len;
            if added >= overlap_len {
                break;
            }
            node = unsafe { (*node).prev };
        }

        let mut wrapped = false;
        for &(node, _) in nodes {
            wrapped = self.window.append(node).last_row_wrapped;
        }

        // Pages after it, for as long as rows wrap onto them.
        node = unsafe { (*nodes[nodes.len() - 1].0).next };
        added = 0;
        while wrapped && !node.is_null() {
            let result = self.window.append(node);
            self.after.push((node, unsafe { (*node).serial }));
            added += result.content_len;
            if added >= overlap_len {
                break;
            }
            wrapped = result.last_row_wrapped;
            node = unsafe { (*node).next };
        }

        true
    }

    /// Whether a page read by the last search, but outside the viewport, changed or is gone. The
    /// fingerprint must be up to date.
    fn neighbors_changed(&self) -> bool {
        let nodes = &self.fingerprint.0;
        // SAFETY: the fingerprint's nodes are live, and so is every node reached from them. The
        // recorded ones may not be, and are only compared.
        let changed = |mut node: *mut Node, read: &[(*mut Node, u64)], forward: bool| unsafe {
            for &(expected, serial) in read {
                if node.is_null() || node != expected || (*node).serial != serial {
                    return true;
                }
                node = if forward { (*node).next } else { (*node).prev };
            }
            false
        };
        // SAFETY: as above.
        let (prev, next) = unsafe { ((*nodes[0].0).prev, (*nodes[nodes.len() - 1].0).next) };
        changed(prev, &self.before, false) || changed(next, &self.after, true)
    }

    /// Find the next match in the viewport, or `None` when exhausted. Port of
    /// `ViewportSearch.next`.
    pub fn next(&mut self) -> Option<Flattened> {
        self.window.next()
    }
}

/// The pages the viewport covers, with their generations. The nodes may be gone, so only compare
/// them. Port of `ViewportSearch.Fingerprint`.
#[derive(Default)]
struct Fingerprint(Vec<(*mut Node, u64)>);

impl Fingerprint {
    /// Match the current viewport. Returns true if that changed anything. Keeps the buffer, so an
    /// unchanged viewport doesn't allocate.
    fn update(&mut self, pages: &PageList) -> bool {
        let tl = pages.get_top_left(Tag::Viewport);
        let br = pages.get_bottom_right(Tag::Viewport);
        let old_len = self.0.len();
        let mut changed = false;
        let mut i = 0;
        // SAFETY: both pins are live, and so are the nodes between them.
        let mut it = unsafe { tl.page_iterator(PageDirection::RightDown, br) };
        while let Some(chunk) = unsafe { it.next() } {
            let entry = (chunk.node, unsafe { (*chunk.node).serial });
            match self.0.get_mut(i) {
                Some(old) => changed |= std::mem::replace(old, entry) != entry,
                None => self.0.push(entry),
            }
            i += 1;
        }
        self.0.truncate(i);
        changed || i != old_len
    }
}

#[cfg(test)]
mod tests;
