//! PageList.zig growCapacity. Carry measured side-table needs, never the
//! inherited allocation itself, so a burst ages out of the next few pages.

use super::{PageList, initial_capacity, std_size};
use crate::page::size::MAX_PAGE_SIZE;
use crate::page::style::StyleSet;
use crate::page::{Amount, Capacity, Page, layout_total_size};

#[derive(Clone, Copy)]
pub(super) struct GrowHint {
    need: Capacity,
    used: Used,
}

// Only presence matters after measurement. Do not retain five pairs of
// machine-sized counters in every history slot.
#[derive(Clone, Copy, Default)]
struct Used {
    styles: bool,
    grapheme_bytes: bool,
    string_bytes: bool,
    hyperlink_set: bool,
    hyperlink_map: bool,
}

fn scaled(mut a: Amount, from: usize, to: usize) -> Amount {
    if from != 0 {
        a.used = ((a.used as u64 * to as u64 / from as u64) as usize).min(a.capacity);
    }
    a
}

fn next_capacity(prev: usize, standard: usize, usage: Amount, request: usize) -> usize {
    standard.max(if usage.used * 3 < usage.capacity {
        request
    } else {
        prev
    })
}

fn headroom(used: usize) -> usize {
    used + used / 2
}

impl GrowHint {
    fn measure(page: &Page, mut need: Capacity) -> Self {
        let prev = page.capacity;
        let used = page.usage();
        let scale = |a| scaled(a, page.size.rows as usize, need.rows as usize);
        let styles = scale(used.styles);
        let graphemes = scale(used.grapheme_bytes);
        let strings = scale(used.string_bytes);
        let links = scale(used.hyperlink_set);
        let cells = scale(used.hyperlink_map);
        need.styles = next_capacity(
            prev.styles as usize,
            need.styles as usize,
            styles,
            StyleSet::capacity_for_count(headroom(styles.used)),
        )
        .min(u16::MAX as usize) as u16;
        need.grapheme_bytes = next_capacity(
            prev.grapheme_bytes as usize,
            need.grapheme_bytes as usize,
            graphemes,
            headroom(graphemes.used),
        )
        .min(u32::MAX as usize) as u32;
        need.string_bytes = next_capacity(
            prev.string_bytes as usize,
            need.string_bytes as usize,
            strings,
            headroom(strings.used),
        )
        .min(u32::MAX as usize) as u32;
        let request = if links.used == 0 {
            0
        } else {
            Page::hyperlink_bytes_for_count(headroom(links.used).max(32))
        };
        need.hyperlink_bytes = next_capacity(
            prev.hyperlink_bytes as usize,
            need.hyperlink_bytes as usize,
            links,
            request,
        )
        .min(u16::MAX as usize) as u16;
        need.hyperlink_cells = next_capacity(
            prev.hyperlink_cells as usize,
            need.hyperlink_cells as usize,
            cells,
            headroom(cells.used),
        )
        .min(u16::MAX as usize) as u16;
        Self {
            need,
            used: Used {
                styles: used.styles.used != 0,
                grapheme_bytes: used.grapheme_bytes.used != 0,
                string_bytes: used.string_bytes.used != 0,
                hyperlink_set: used.hyperlink_set.used != 0,
                hyperlink_map: used.hyperlink_map.used != 0,
            },
        }
    }

    fn capacity(self, history: &[Option<Self>; 3]) -> Capacity {
        let mut cap = self.need;
        if let Some(newest) = history[0] {
            // Stop carrying a dimension after two consecutive pages without it.
            macro_rules! carry {
                ($dim:ident, $usage:ident) => {{
                    cap.$dim = cap.$dim.max(newest.need.$dim);
                    if self.used.$usage || newest.used.$usage {
                        for older in history[1..].iter().flatten() {
                            cap.$dim = cap.$dim.max(older.need.$dim);
                        }
                    }
                }};
            }
            carry!(styles, styles);
            carry!(grapheme_bytes, grapheme_bytes);
            carry!(string_bytes, string_bytes);
            carry!(hyperlink_bytes, hyperlink_set);
            carry!(hyperlink_cells, hyperlink_map);
        }
        let size = layout_total_size(cap);
        let pool = std_size();
        if size > pool
            && let Some(fit) = cap.fit_rows(pool)
            && u64::from(fit.rows) * size as u64 * 10 >= u64::from(cap.rows) * pool as u64 * 9
        {
            return fit;
        }
        if size > MAX_PAGE_SIZE {
            initial_capacity(cap.cols)
        } else {
            cap
        }
    }
}

impl PageList {
    pub(super) fn grow_capacity(&mut self) -> Capacity {
        let page = unsafe { &(*self.pages.last).data };
        let hint = GrowHint::measure(page, initial_capacity(self.cols));
        let cap = hint.capacity(&self.grow_hints);
        self.grow_hints.rotate_right(1);
        self.grow_hints[0] = Some(hint);
        cap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Rgb;
    use crate::page::style::{Color, Style};
    use crate::pagelist::IncreaseCapacity;

    fn fill_styles(s: &mut PageList, count: usize) {
        let page = unsafe { &mut (*s.last_node()).data };
        let base = page.memory_mut();
        for i in 0..count {
            let style = Style {
                bg_color: Color::Rgb(Rgb::new(i as u8, (i >> 8) as u8, 1)),
                ..Default::default()
            };
            unsafe { page.styles().add(base, style) }.unwrap();
        }
    }

    fn next_page(s: &mut PageList) -> Capacity {
        let page = unsafe { &(*s.last_node()).data };
        s.grow_rows((page.capacity.rows - page.size.rows) as usize);
        assert!(s.grow());
        unsafe { (*s.last_node()).data.capacity }
    }

    #[test]
    fn scale_usage_and_headroom() {
        let amount = Amount {
            used: 300,
            capacity: 500,
        };
        assert_eq!(scaled(amount, 450, 600).used, 400);
        assert_eq!(scaled(amount, 1200, 600).used, 150);
        assert_eq!(scaled(amount, 0, 600), amount);
        assert_eq!(scaled(amount, 1, 600).used, 500);
        let trimmed = scaled(amount, 450, 600);
        assert_eq!(next_capacity(1024, 128, trimmed, 600), 1024);
        let light = scaled(Amount { used: 90, ..amount }, 450, 600);
        assert_eq!(next_capacity(1024, 128, light, headroom(light.used)), 180);
    }

    #[test]
    fn carry_expires_after_two_unused_pages_and_reset() {
        for light in [0, 12] {
            let mut s = PageList::init(80, 24, None);
            for _ in 0..2 {
                unsafe { s.increase_capacity(s.last_node(), Some(IncreaseCapacity::Styles)) }
                    .unwrap();
            }
            let styles = unsafe { (*s.last_node()).data.capacity.styles };
            fill_styles(&mut s, styles as usize / 2);
            assert_eq!(next_page(&mut s).styles, styles);
            for _ in 0..2 {
                if light == 0 {
                    break;
                }
                fill_styles(&mut s, light);
                assert_eq!(next_page(&mut s).styles, styles);
            }
            assert_eq!(next_page(&mut s).styles, styles);
            assert_eq!(next_page(&mut s), initial_capacity(80));
            s.reset();
            assert!(s.grow_hints.iter().all(Option::is_none));
        }
    }

    #[test]
    fn trim_only_if_pool_retains_ninety_percent_density() {
        for cols in [5, 80] {
            let mut seen = [false; 2];
            for shift in 1..=8 {
                let mut need = initial_capacity(cols);
                need.styles <<= shift;
                let heap = layout_total_size(need);
                if heap <= std_size() {
                    continue;
                }
                let hint = GrowHint {
                    need,
                    used: Used::default(),
                };
                let cap = hint.capacity(&[None; 3]);
                let pool = need.fit_rows(std_size()).filter(|f| {
                    f.rows as f64 / std_size() as f64 >= 0.9 * need.rows as f64 / heap as f64
                });
                seen[pool.is_some() as usize] = true;
                assert_eq!(cap, pool.unwrap_or(need));
            }
            assert_eq!(seen, [true, true]);
        }
    }

    #[test]
    fn oversized_burst_returns_to_byte_budget() {
        let mut s = PageList::init(80, 24, Some(8 * std_size()));
        while s.total_pages() < 8 {
            next_page(&mut s);
        }
        for _ in 0..7 {
            unsafe { s.increase_capacity(s.last_node(), Some(IncreaseCapacity::Styles)) }.unwrap();
        }
        let styles = unsafe { (*s.last_node()).data.capacity.styles };
        fill_styles(&mut s, styles as usize / 2);
        assert!(s.page_size_bytes() > s.max_size());
        assert_eq!(next_page(&mut s).styles, styles);
        assert!(s.page_size_bytes() <= s.max_size());
        for _ in 0..10 {
            next_page(&mut s);
        }
        assert_eq!(s.page_size_bytes(), s.max_size());
    }

    #[test]
    fn mostly_unused_styles_and_strings_shrink_to_headroom_on_growth() {
        use crate::page::HyperlinkInsertId;
        let mut s = PageList::init(80, 24, None);
        let standard = initial_capacity(80);
        for dim in [IncreaseCapacity::Styles, IncreaseCapacity::StringBytes] {
            for _ in 0..4 {
                unsafe { s.increase_capacity(s.last_node(), Some(dim)) }.unwrap();
            }
        }
        let cap = unsafe { (*s.last_node()).data.usage() };
        fill_styles(&mut s, cap.styles.capacity / 4);
        let page = unsafe { &mut (*s.last_node()).data };
        let uri = vec![b'x'; cap.string_bytes.capacity * 3 / 10];
        let id = page
            .insert_hyperlink(&uri, HyperlinkInsertId::Implicit(1))
            .unwrap();
        let (row, cell) = page.get_row_and_cell(0, 0);
        unsafe { page.set_hyperlink(row, cell, id) }.unwrap();
        let usage = page.usage();
        let next = next_page(&mut s);
        assert_eq!(
            next.styles as usize,
            StyleSet::capacity_for_count(headroom(usage.styles.used))
        );
        assert_eq!(
            next.string_bytes as usize,
            headroom(usage.string_bytes.used)
        );
        assert!(next.styles > standard.styles && next.styles < 16 * standard.styles);
        assert!(
            next.string_bytes > standard.string_bytes
                && next.string_bytes < 16 * standard.string_bytes
        );
    }

    #[test]
    fn sparse_links_carry_a_minimum_set_without_growing_the_cell_map() {
        use crate::page::{Cell, HyperlinkInsertId};
        let standard = initial_capacity(80);
        // Model a page whose link set grew earlier in the stream.
        let mut page = Page::init(Capacity {
            hyperlink_bytes: Page::hyperlink_bytes_for_count(64) as u16,
            ..standard
        });
        assert_eq!(GrowHint::measure(&page, standard).need, standard);
        for y in 0..5 {
            let id = page
                .insert_hyperlink(b"u", HyperlinkInsertId::Implicit(y))
                .unwrap();
            let (row, cell) = page.get_row_and_cell(0, y as usize);
            // SAFETY: one new reference per cell, on distinct in-bounds rows.
            unsafe {
                (*row).mark_written();
                *cell = Cell::init(65);
                page.set_hyperlink(row, cell, id).unwrap();
            }
        }
        let need = GrowHint::measure(&page, standard).need;
        assert!(need.hyperlink_bytes as usize >= Page::hyperlink_bytes_for_count(32));
        assert_eq!(need.hyperlink_cells, standard.hyperlink_cells);
    }

    #[test]
    fn narrow_growth_fits_pool_and_only_replaces_the_requested_page() {
        let mut s = PageList::init(20, 24, None);
        let mut need = initial_capacity(20);
        need.styles = 129;
        s.grow_hints[0] = Some(GrowHint {
            need,
            used: Used {
                styles: true,
                ..Default::default()
            },
        });
        let first = s.first_node();
        let second_capacity = next_page(&mut s);
        assert_eq!(second_capacity, need.fit_rows(std_size()).unwrap());
        let second = s.last_node();
        // SAFETY: both pages are live. Only the first is replaced.
        unsafe {
            let styles = (*first).data.capacity.styles;
            let new = s
                .increase_capacity(first, Some(IncreaseCapacity::Styles))
                .unwrap();
            assert_eq!((*new).data.capacity.styles, styles * 2);
            assert_eq!(s.last_node(), second);
            assert_eq!((*second).data.capacity, second_capacity);
            assert_eq!((*second).prev, new);
        }
    }

    #[test]
    fn prune_rebuilds_a_larger_layout_in_the_same_buffer() {
        let styles = 4 * Capacity::std().styles;
        let Some(standard) = (256..u16::MAX).map(initial_capacity).find(|&cap| {
            let larger = layout_total_size(Capacity { styles, ..cap });
            cap.rows > 4 && layout_total_size(cap) < larger && larger <= std_size()
        }) else {
            // Some platform page sizes leave no room for a larger layout.
            return;
        };
        let mut s = PageList::init(standard.cols, 4, Some(4 * std_size()));
        s.grow_rows(4 * standard.rows as usize - 4);
        let first = s.first_node();
        // SAFETY: the first page stays live while the last is replaced.
        let base = unsafe { (*first).data.memory() };
        for _ in 0..2 {
            unsafe { s.increase_capacity(s.last_node(), Some(IncreaseCapacity::Styles)) }.unwrap();
        }
        fill_styles(&mut s, styles as usize / 2);
        let next = s.grow_node().unwrap();
        assert_eq!(next, first);
        s.grow_rows(standard.rows as usize - 1);
        // SAFETY: next is now full and owns all rows of the new layout.
        unsafe {
            let page = &(*next).data;
            assert_eq!(page.memory(), base);
            assert_eq!(page.capacity.styles, styles);
            for y in 0..page.size.rows {
                let (row, cell) = page.get_row_and_cell(standard.cols as usize - 1, y as usize);
                (*row).mark_written();
                *cell = crate::page::Cell::init(65);
            }
        }
        let capacity = unsafe { (*next).data.usage().styles.capacity };
        fill_styles(&mut s, capacity - 1);
        assert_eq!(unsafe { (*next).data.usage().styles.used }, capacity - 1);
        s.assert_integrity();
    }

    #[test]
    fn idle_buffer_is_reclaimed_and_reused_for_a_wider_page() {
        let mut pool = super::super::MemoryPool::init(1);
        let node = pool.allocate_node(initial_capacity(80), 1);
        // SAFETY: the pool owns the detached node between destroy and allocate.
        unsafe {
            let base = (*node).data.memory_mut();
            let len = (*node).data.byte_len();
            // Dirty even the unused pool tail. No typed page contents
            // may be read until the allocation has been reinitialized.
            base.write_bytes(0xa5, len);
            pool.destroy_node(node);
            assert_eq!(pool.free_nodes.len(), 1);
            let reused = pool.allocate_node(initial_capacity(120), 2);
            assert_eq!(reused, node);
            assert_eq!((*reused).data.memory(), base);
            assert_eq!((*reused).data.size.cols, 120);
            let page = &(*reused).data;
            let headers = usize::from(page.capacity.rows) * size_of::<crate::page::Row>();
            let bytes = std::slice::from_raw_parts(page.memory(), len);
            assert!(bytes[headers..].iter().all(|&b| b == 0));
            pool.destroy_node(reused);
        }
    }

    #[test]
    fn pool_reuses_zeroed_backing_for_different_layouts() {
        let mut s = PageList::init(80, 24, None);
        let first = s.first_node();
        let base = unsafe { (*first).data.memory() };
        unsafe { *(*first).data.get_row_and_cell(0, 0).1 = crate::page::Cell::init(65) };
        s.reset();
        let page = unsafe { &(*s.first_node()).data };
        assert_eq!(page.memory(), base);
        assert!(unsafe { (*page.get_row_and_cell(0, 0).1).is_empty() });
        assert_eq!(page.usage().styles.used, 0);
    }
}
