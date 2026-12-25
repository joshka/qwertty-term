//! Serial-based traversal of cold pages (PageList.zig:5626–5969).
use super::{Node, PageList, Tag, std_size};
use crate::compress::{CompressionMode, CompressionResult, MemoryUsage, can_reclaim};
use crate::terminal::{ScreenKey, Terminal};

#[derive(Default)]
pub(super) struct State {
    activity: u64,
    last: Option<u64>,
    next: u64,
    verifying: bool,
    changed: bool,
}

impl State {
    pub(super) fn mark(&mut self) {
        self.activity = (self.activity + 1) & ((1 << 48) - 1);
    }
    pub(super) fn reset(&mut self) {
        *self = Self {
            activity: self.activity,
            ..Self::default()
        };
    }
    pub(super) fn restart(&mut self) {
        self.reset();
        self.mark();
    }
}

#[derive(Clone, Copy)]
struct Cold {
    current: *mut Node,
    active: *mut Node,
    first: *mut Node,
    last: *mut Node,
}

impl Cold {
    fn new(list: &PageList) -> Self {
        Self {
            current: list.pages.first,
            active: list.get_top_left(Tag::Active).node,
            first: list.get_top_left(Tag::Viewport).node,
            last: list.get_bottom_right(Tag::Viewport).unwrap().node,
        }
    }

    /// SAFETY: the list must remain live and structurally unchanged.
    unsafe fn next(&mut self) -> Option<*mut Node> {
        unsafe {
            while self.current != self.active {
                if self.current == self.first {
                    while self.current != self.active && self.current != self.last {
                        self.current = (*self.current).next;
                    }
                    if self.current == self.active {
                        break;
                    }
                    self.current = (*self.current).next;
                    continue;
                }
                let node = self.current;
                self.current = (*node).next;
                return Some(node);
            }
        }
        None
    }
}

impl PageList {
    /// Estimate resident backing and encoded bytes without faulting pages in.
    pub fn memory_usage(&self) -> MemoryUsage {
        let mut result = MemoryUsage {
            virtual_bytes: self.page_size + self.pool.free_pages() * std_size(),
            ..Default::default()
        };
        let mut node = self.pages.first;
        while !node.is_null() {
            // SAFETY: node is live and the list is borrowed throughout.
            unsafe {
                let page = &(*node).data;
                result.pages += 1;
                if let Some(len) = page.compressed_len() {
                    result.compressed_pages += 1;
                    result.compressed_bytes += len;
                    result.resident_bytes += page.byte_len() - page.raw_len() + len;
                } else {
                    result.resident_bytes += page.byte_len();
                }
                node = (*node).next;
            }
        }
        result
    }

    pub fn compress(&mut self, mode: CompressionMode) -> CompressionResult {
        use CompressionResult::*;
        let mut it = Cold::new(self);
        let state = &mut self.compression;
        if !can_reclaim() {
            state.reset();
            return Unsupported;
        }
        // SAFETY: compression only changes the backing of the current page.
        // No nodes or links are changed during this traversal.
        unsafe {
            if mode == CompressionMode::Full {
                while let Some(node) = it.next() {
                    (*node).data.compress();
                }
                state.reset();
                return Complete;
            }
            if let Some(last) = state.last {
                let mut resume = it;
                state.last = None;
                while let Some(node) = resume.next() {
                    if (*node).serial >= state.next {
                        break;
                    }
                    if (*node).serial == last {
                        state.last = Some(last);
                        it = resume;
                        break;
                    }
                }
            }
            state.next = self.page_serial;
            for _ in 0..8 {
                let Some(node) = it.next() else { break };
                state.last = Some((*node).serial);
                if (*node).data.compressed_len().is_some() {
                    continue;
                }
                state.changed |= (*node).data.compress();
                break;
            }
        }
        if it.current != it.active {
            return Pending;
        }
        let done = state.verifying && !state.changed;
        state.reset();
        if done {
            Complete
        } else {
            state.verifying = true;
            Pending
        }
    }
}

impl Terminal {
    /// Compress primary scrollback, including when the alternate screen is active.
    pub fn compress(&mut self, mode: CompressionMode) -> CompressionResult {
        self.screens.primary_mut().pages.compress(mode)
    }

    /// Compare with a saved token to detect new work after an idle interval.
    pub fn compression_activity(&self) -> u64 {
        self.screens
            .get(ScreenKey::Primary)
            .unwrap()
            .pages
            .compression
            .activity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::{CompressionMode::*, CompressionResult::*};
    use crate::page::{Capacity, Cell, Page};
    use crate::pagelist::{Resize, Scroll};
    use crate::point::Point;

    fn page(n: u32) -> Page {
        let page = Page::init(Capacity::new(10, 2));
        unsafe {
            *page.get_row_and_cell(0, 0).1 = Cell::init(n);
        }
        page
    }
    fn list(history: u32) -> PageList {
        PageList::from_pages(
            10,
            2,
            None,
            None,
            (0..=history).map(|n| page(65 + n)).collect(),
        )
    }
    fn drain(s: &mut PageList) {
        for _ in 0..s.total_pages() * 3 + 3 {
            if s.compress(Incremental) == Complete {
                return;
            }
        }
        panic!("incremental compression failed to converge");
    }

    #[test]
    fn full_and_incremental_skip_spanning_viewport_and_mixed_active() {
        if !can_reclaim() {
            return;
        }
        for mode in [Incremental, Full] {
            let mut s = list(5);
            s.scroll(Scroll::Row(1));
            let before = s.memory_usage();
            if mode == Full {
                assert_eq!(s.compress(mode), Complete);
            } else {
                drain(&mut s);
            }
            let stats = s.memory_usage();
            assert_eq!(stats.compressed_pages, 3);
            assert_eq!(stats.virtual_bytes, before.virtual_bytes);
            assert!(stats.resident_bytes < before.resident_bytes);
            assert_eq!(
                stats.resident_bytes,
                stats.compressed_bytes + before.resident_bytes / 2
            );
            assert_eq!(s.memory_usage(), stats);
            s.scroll(Scroll::Active);
            drain(&mut s);
            assert_eq!(s.memory_usage().compressed_pages, 5);
            let first = unsafe { &*s.pages.first };
            assert_eq!(
                unsafe { (*first.preserved_page().get_row_and_cell(0, 0).1).codepoint() },
                65
            );
            assert_eq!(s.memory_usage().compressed_pages, 5);
            assert_eq!(
                s.get_cell(Point::screen(0, 0))
                    .unwrap()
                    .page_cell()
                    .codepoint(),
                65
            );
            assert_eq!(s.memory_usage().compressed_pages, 4);
        }
        let mut mixed = PageList::from_pages(10, 3, None, None, vec![page(65), page(66)]);
        drain(&mut mixed);
        assert_eq!(mixed.memory_usage().compressed_pages, 0);
    }

    #[test]
    fn verification_revisits_reads_and_bounds_inspection() {
        if !can_reclaim() {
            return;
        }
        let mut s = list(10);
        assert_eq!(s.compress(Incremental), Pending);
        assert_eq!(s.memory_usage().compressed_pages, 1);
        // SAFETY: compression keeps the page in the list.
        let first = unsafe { s.get_cell(Point::screen(0, 0)).unwrap().detach() };
        assert_eq!(first.page_cell().codepoint(), 65);
        assert_eq!(s.memory_usage().compressed_pages, 0);
        drain(&mut s);
        assert_eq!(s.memory_usage().compressed_pages, 10);
        assert_eq!(s.compress(Incremental), Pending);
        assert_eq!(s.compression.last, Some(7));
        assert_eq!(first.page_cell().codepoint(), 65);
        assert_eq!(s.memory_usage().compressed_pages, 9);
        drain(&mut s);
        assert_eq!(s.memory_usage().compressed_pages, 10);
    }

    #[test]
    fn prepend_activity_restart_and_reset() {
        if !can_reclaim() {
            return;
        }
        let mut s = list(2);
        s.scroll(Scroll::Top);
        let token = s.compression.activity;
        assert!(s.prepend_history(page(64), true));
        assert_eq!(s.memory_usage().compressed_pages, 0);
        assert_ne!(s.compression.activity, token);
        s.scroll(Scroll::Active);
        assert!(s.prepend_history(page(63), true));
        assert_eq!(s.memory_usage().compressed_pages, 1);
        assert_eq!(s.compress(Incremental), Pending);
        assert!(s.prepend_history(page(62), false));
        assert_eq!(s.compress(Incremental), Pending);
        assert_eq!(s.compression.last, Some(unsafe { (*s.pages.first).serial }));
        s.scroll(Scroll::Active);
        assert!(s.compression.last.is_none());
        drain(&mut s);
        let token = s.compression.activity;
        s.reset();
        assert_eq!(s.compression.activity, token);
        assert_eq!(s.memory_usage().compressed_pages, 0);
    }

    #[test]
    fn resize_reflow_and_erase_restore_only_live_bytes() {
        if !can_reclaim() {
            return;
        }
        let mut s = list(4);
        s.compress(Full);
        let token = s.compression.activity;
        s.resize(Resize {
            rows: Some(4),
            ..Default::default()
        });
        assert_ne!(token, s.compression.activity);
        assert_eq!(
            s.get_cell(Point::active(0, 0))
                .unwrap()
                .page_cell()
                .codepoint(),
            68
        );
        s.resize(Resize {
            cols: Some(5),
            ..Default::default()
        });
        assert_eq!(
            s.get_cell(Point::screen(0, 0))
                .unwrap()
                .page_cell()
                .codepoint(),
            65
        );
        s.compress(Full);
        s.erase_history(None);
        assert_eq!(s.total_rows(), 4);
    }

    #[test]
    fn erase_and_prune_mark_activity_once_per_operation() {
        let mut s = list(4);
        s.erase_history(None);
        assert_eq!(s.compression.activity, 1);
        let mut s = PageList::init(80, 24, None);
        while s.total_pages() < 4 {
            s.grow();
        }
        let token = s.compression.activity;
        s.set_max_lines(Some(0));
        assert!(s.total_pages() <= 2);
        assert_eq!(s.compression.activity, token + 1);
    }

    #[test]
    fn virtual_bytes_follow_builder_clone_and_reset() {
        if !can_reclaim() || cfg!(miri) {
            return;
        }
        let page = Page::init(Capacity::std());
        let mut list = PageList::from_pages(215, 215, None, None, vec![page]);
        assert_eq!(list.memory_usage().virtual_bytes, 4 * std_size());
        let copy = list.clone(Point::screen(0, 0), None, None);
        assert_eq!(copy.memory_usage().virtual_bytes, std_size());
        list.reset();
        assert_eq!(list.memory_usage().virtual_bytes, std_size());
    }

    #[test]
    fn memory_usage_for_plain_scrollback() {
        if !can_reclaim() {
            return;
        }
        let mut s = PageList::init(80, 24, None);
        if !cfg!(miri) {
            let fresh = s.memory_usage();
            assert_eq!(fresh.virtual_bytes, super::super::PAGE_PREHEAT * std_size());
            assert_eq!(fresh.resident_bytes, std_size());
        }
        let rows = if cfg!(miri) { 700 } else { 10_000 };
        for _ in 0..rows {
            s.grow();
            let pin = s.get_bottom_right(Tag::Active).unwrap();
            let page = unsafe { &(*pin.node).data };
            for (x, &b) in b"a typical line of text written to the terminal"
                .iter()
                .enumerate()
            {
                unsafe {
                    *page.get_row_and_cell(x, usize::from(pin.y)).1 = Cell::init(b.into());
                }
            }
        }
        let before = s.memory_usage();
        s.compress(Full);
        let after = s.memory_usage();
        eprintln!("scrollback {rows}: {before:?} -> {after:?}");
        assert!(after.resident_bytes < before.resident_bytes);
        assert_eq!(after.virtual_bytes, before.virtual_bytes);
    }

    #[test]
    fn malformed_blocks_are_discarded_on_reset_prune_and_drop() {
        if !can_reclaim() {
            return;
        }
        for action in 0..3 {
            let mut s = list(3);
            s.compress(Full);
            unsafe {
                (*s.pages.first).data.corrupt_block();
            }
            match action {
                0 => s.reset(),
                1 => s.erase_history(None),
                _ => drop(s),
            }
        }
    }

    #[test]
    fn incompressible_candidate_does_not_stall_a_pass() {
        if !can_reclaim() {
            return;
        }
        for mode in [Full, Incremental] {
            // No typed side tables. Every bit pattern in rows and cells is
            // valid for compression, but never follow the random row offsets.
            let mut noisy = Page::init(Capacity {
                cols: 10,
                rows: 2,
                styles: 0,
                hyperlink_bytes: 0,
                hyperlink_cells: 0,
                grapheme_bytes: 0,
                string_bytes: 0,
            });
            let mut state = 42u32;
            for b in unsafe { std::slice::from_raw_parts_mut(noisy.memory_mut(), noisy.raw_len()) }
            {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                *b = state as u8;
            }
            let mut s = PageList::from_pages(10, 2, None, None, vec![noisy, page(66), page(67)]);
            if mode == Full {
                s.compress(Full);
            } else {
                assert_eq!(s.compress(Incremental), Pending);
                assert_eq!(s.memory_usage().compressed_pages, 0);
                drain(&mut s);
            }
            let stats = s.memory_usage();
            assert_eq!(stats.compressed_pages, 1);
            s.compress(Full);
            assert_eq!(s.memory_usage(), stats);
        }
    }

    #[test]
    fn oversized_and_partially_used_pool_backing() {
        if !can_reclaim() {
            return;
        }
        let small = Page::init_at_least(Capacity::new(10, 2), std_size());
        assert!(small.raw_len() < small.byte_len());
        let tail = small.byte_len() - small.raw_len();
        let mut big = Page::init(Capacity::new(512, 128));
        big.size.cols = 10;
        assert!(big.byte_len() > std_size());
        let base = big.memory();
        let active = page(65);
        let live = active.byte_len();
        let mut s = PageList::from_pages(10, 2, None, None, vec![small, big, active]);
        s.compress(Full);
        let stats = s.memory_usage();
        assert_eq!(stats.compressed_pages, 2);
        assert_eq!(stats.resident_bytes, tail + live + stats.compressed_bytes);
        assert_eq!(unsafe { (*(*s.pages.first).next).data.memory() }, base);
        assert_eq!(s.memory_usage().compressed_pages, 1);
    }

    #[test]
    fn replacement_and_tail_growth_resume_by_serial() {
        if !can_reclaim() {
            return;
        }
        let mut s = list(5);
        assert_eq!(s.compress(Incremental), Pending);
        let token = s.compression.activity;
        s.grow();
        assert_ne!(s.compression.activity, token);
        assert_eq!(s.compress(Incremental), Pending);
        assert_eq!(s.compression.last, Some(1));
        let first = s.pages.first;
        let token = s.compression.activity;
        let replacement = unsafe { s.increase_capacity(first, None).unwrap() };
        assert_ne!(s.compression.activity, token);
        assert_eq!(s.compress(Incremental), Pending);
        assert_eq!(s.compression.last, Some(unsafe { (*replacement).serial }));
        s.erase_row(Point::screen(0, 0));
        drain(&mut s);
        assert!(s.memory_usage().compressed_pages > 0);
    }

    #[test]
    fn failed_allocation_or_decommit_preserves_resident_page_and_advances() {
        if !can_reclaim() {
            return;
        }
        for at_decommit in [false, true] {
            let mut s = list(2);
            unsafe {
                (*s.pages.first).data.fail_next_compression(at_decommit);
            }
            assert_eq!(s.compress(Incremental), Pending);
            assert_eq!(s.memory_usage().compressed_pages, 0);
            assert_eq!(
                s.get_cell(Point::screen(0, 0))
                    .unwrap()
                    .page_cell()
                    .codepoint(),
                65
            );
            assert_eq!(s.compress(Incremental), Pending);
            assert_eq!(s.memory_usage().compressed_pages, 1);
            drain(&mut s);
            assert_eq!(s.memory_usage().compressed_pages, 2);
        }
    }

    #[test]
    fn prune_reuses_cold_mapping_without_decoding() {
        if !can_reclaim() {
            return;
        }
        let mut s = PageList::init(80, 24, Some(3 * std_size()));
        let capacity = unsafe { usize::from((*s.pages.first).data.capacity.rows) };
        s.grow_rows(2 * capacity);
        assert_eq!(s.total_pages(), 3);
        let first = s.pages.first;
        let base = unsafe { (*first).data.memory() };
        let serial = unsafe { (*first).serial };
        s.compress(Incremental);
        unsafe {
            (*first).data.corrupt_block();
        }
        let max = s.total_rows() * 2;
        for _ in 0..max {
            if s.pages.first != first {
                break;
            }
            s.grow();
        }
        assert_eq!(s.pages.last, first);
        assert_ne!(unsafe { (*first).serial }, serial);
        assert_eq!(unsafe { (*first).data.memory() }, base);
        drain(&mut s);
    }
}
