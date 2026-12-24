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
