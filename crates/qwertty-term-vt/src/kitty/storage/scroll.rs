//! Margin-aware Kitty placement scrolling (graphics_storage.zig at vt-1.1.0).
//!
//! Tracked pins follow row operations, which may shift the active window or
//! rotate only a subset of its rows. Record the desired final positions first,
//! then resolve them against the settled page list.

use super::{Image, PinIndex, Placement, PlacementKey, TerminalGeometry};
use crate::point::{Coordinate, Point, Tag};
use crate::terminal::{ScrollingRegion, Terminal};

/// How the underlying row operation affects the active area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollOp {
    /// Creating scrollback changes every active pin's row.
    WindowShift,
    /// Only pins in the region's rows can move.
    InPlace,
}

/// Active coordinates to restore after the row operation. Store keys so a
/// removed placement cannot leave a dangling pointer between the two calls.
#[must_use = "finish the margin scroll with end after moving rows"]
pub struct ScrollMargins {
    restores: Vec<(PlacementKey, Point)>,
}

impl ScrollMargins {
    /// Begin an IND, RI, SU or SD scroll. Negative deltas shift content up.
    /// Full-screen scrolling follows the tracked pins without intervention.
    pub fn begin(t: &mut Terminal, delta: isize, op: ScrollOp) -> Option<Self> {
        let region = t.scrolling_region;
        if t.screen().kitty_images.placements.is_empty()
            || (region.top == 0
                && region.bottom == t.rows - 1
                && region.left == 0
                && region.right == t.cols - 1)
        {
            return None;
        }
        let geo = TerminalGeometry::new(t.cols, t.rows, t.width_px, t.height_px);
        let limit = (region.bottom - region.top) as isize + 1;
        let delta = delta.clamp(-limit, limit) as i64;
        let screen = t.screen_mut();
        let storage = &mut screen.kitty_images;
        let pins = PinIndex::new(&screen.pages, storage.placements.len());
        let mut restores = Vec::new();
        let mut removed = Vec::new();
        let mut clipped = false;
        for (&key, p) in &mut storage.placements {
            let Some(pin) = pins.get(p) else {
                continue;
            };
            if pin.garbage {
                continue;
            }
            let Some(point) = screen.pages.point_from_pin(Tag::Active, pin) else {
                continue;
            };
            let coord = point.coord();
            if op == ScrollOp::InPlace
                && !(u32::from(region.top)..=u32::from(region.bottom)).contains(&coord.y)
            {
                continue;
            }

            let mut destination = point;
            if let Some(image) = storage.images.get(&key.image_id)
                && let Some(span) = p.contained_rows(image, &geo, region, coord)
            {
                let y = i64::from(coord.y) + delta;
                let above = i64::from(region.top) - y;
                let below = y + i64::from(span) - 1 - i64::from(region.bottom);
                let count = above.max(below).max(0) as u32;
                if count > 0 {
                    if count >= span || !p.clip(image, &geo, count, span, above > 0) {
                        removed.push(key);
                        continue;
                    }
                    clipped = true;
                }
                destination = Point::active(coord.x, y.max(i64::from(region.top)) as u32);
            }
            restores.push((key, destination));
        }

        if clipped || !removed.is_empty() {
            for key in removed {
                storage.remove_placement(&mut screen.pages, key);
            }
            storage.remove_orphans(&mut screen.pages, false);
            storage.mark_mutated();
        }
        Some(Self { restores })
    }

    /// Restore surviving placements on the same screen after moving its rows.
    pub fn end(self, t: &mut Terminal) {
        let screen = t.screen_mut();
        let pins = PinIndex::new(&screen.pages, self.restores.len());
        for (key, point) in self.restores {
            if let Some(p) = screen.kitty_images.placements.get(&key)
                && let Some(ptr) = pins.pointer(p)
                && let Some(pin) = screen.pages.pin(point)
            {
                // SAFETY: the active placement still owns this tracked pin.
                unsafe { *ptr = pin };
            }
        }
    }
}

impl Placement {
    /// A placement straddling any margin stays where it was. Its horizontal
    /// extent is bounded by the screen even if it extends past the last column.
    fn contained_rows(
        &self,
        image: &Image,
        geo: &TerminalGeometry,
        region: ScrollingRegion,
        coord: Coordinate,
    ) -> Option<u32> {
        let (cols, rows) = self.grid_size(image, geo);
        if rows == 0 || cols == 0 || coord.x < region.left || coord.y < u32::from(region.top) {
            return None;
        }
        let right = u32::from(coord.x)
            .saturating_add(cols - 1)
            .min(u32::from(geo.cols - 1));
        let bottom = coord.y.saturating_add(rows - 1);
        (right <= u32::from(region.right) && bottom <= u32::from(region.bottom)).then_some(rows)
    }

    /// Materialize the intersected source after a partial vertical clip.
    /// A zero height means "full image", so discard empty results instead.
    fn clip(
        &mut self,
        image: &Image,
        geo: &TerminalGeometry,
        count: u32,
        span: u32,
        top: bool,
    ) -> bool {
        debug_assert!(count > 0 && count < span);
        let src = self.source_rect(image);
        let cell_height = geo.cell_size().1;
        let height = if self.rows > 0 {
            // Scaled rows each cover an equal fraction of the source.
            let crop = u64::from(src.height) * u64::from(count) / u64::from(span);
            src.height - crop as u32
        } else if top {
            src.height.saturating_sub(cell_height.saturating_mul(count))
        } else {
            // The leading offset consumes pixels in the first visible row.
            let visible = cell_height.saturating_mul(span - count);
            src.height
                .min(visible.saturating_sub(self.cell_offset(geo).1))
        };
        if height == 0 {
            return false;
        }
        self.source_x = src.x;
        self.source_y = if top {
            src.y + (src.height - height)
        } else {
            src.y
        };
        self.source_width = src.width;
        self.source_height = height;
        self.rows = self.rows.saturating_sub(count);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitty::storage::{Location, Relative};
    use crate::modes::Mode;
    use crate::terminal::Options;

    fn image(width: u32, height: u32) -> Image {
        Image {
            id: 1,
            width,
            height,
            ..Image::default()
        }
    }

    #[test]
    fn cell_offsets_stay_within_explicit_destination_rectangle() {
        let geo = TerminalGeometry::new(5, 5, 50, 100);
        let p = Placement {
            x_offset: 3,
            y_offset: 4,
            columns: 2,
            rows: 1,
            ..Placement::new(Location::Virtual)
        };
        let img = image(4, 3);
        assert_eq!(p.pixel_size(&img, &geo), (17, 16));
        assert_eq!(p.grid_size(&img, &geo), (2, 1));
    }

    #[test]
    fn cell_offsets_clamp_to_cell_bounds() {
        let geo = TerminalGeometry::new(5, 5, 50, 100);
        let p = Placement {
            x_offset: u32::MAX,
            y_offset: u32::MAX,
            columns: 1,
            rows: 1,
            ..Placement::new(Location::Virtual)
        };
        assert_eq!(p.cell_offset(&geo), (9, 19));
        assert_eq!(p.pixel_size(&image(1, 1), &geo), (1, 1));
    }

    #[test]
    fn default_source_rectangle_is_intersected_before_sizing() {
        let p = Placement {
            source_x: 3,
            source_y: 1,
            ..Placement::new(Location::Virtual)
        };
        assert_eq!(
            p.pixel_size(&image(4, 3), &TerminalGeometry::new(5, 5, 0, 0)),
            (1, 2)
        );
    }

    #[test]
    fn explicit_source_rectangle_is_intersected_before_sizing() {
        let p = Placement {
            source_x: 8,
            source_y: 7,
            source_width: 8,
            source_height: 8,
            columns: 2,
            ..Placement::new(Location::Virtual)
        };
        assert_eq!(
            p.pixel_size(&image(10, 10), &TerminalGeometry::new(10, 10, 100, 100)),
            (20, 30)
        );
    }

    #[test]
    fn placement_geometry_handles_untrusted_dimensions() {
        let max = u32::MAX;
        let mut geo = TerminalGeometry::new(2, 2, max, max);
        let img = image(1, 1);
        for (columns, rows) in [(3, 3), (3, 0), (0, 3)] {
            let p = Placement {
                columns,
                rows,
                source_height: max,
                source_width: max,
                ..Placement::new(Location::Virtual)
            };
            assert_eq!(p.pixel_size(&img, &geo), (max, max));
        }
        let mut p = Placement {
            x_offset: max,
            y_offset: max,
            ..Placement::new(Location::Virtual)
        };
        geo = TerminalGeometry::new(2, 2, 2, 2);
        assert_eq!(p.grid_size(&img, &geo), (1, 1));
        let mut pages = crate::pagelist::PageList::init(2, 2, None);
        let ptr = pages.track_pin(pages.pin(Point::active(0, 0)).unwrap());
        p.location = Location::Pin(ptr);
        p.columns = max;
        p.rows = 1;
        // SAFETY: pages owns this pin until the explicit untrack below.
        unsafe {
            assert_eq!(p.rect(&pages, &img, &geo).unwrap().bottom_right.x(), 1);
            (*ptr).garbage = true;
            assert!(p.rect(&pages, &img, &geo).is_none());
            (*ptr).garbage = false;
            geo = TerminalGeometry::new(2, 2, 0, 0);
            p.columns = 1;
            p.rows = 0;
            assert_eq!(p.grid_size(&img, &geo), (0, 0));
            assert!(p.rect(&pages, &img, &geo).is_none());
        }
        pages.untrack_pin(ptr);
    }

    fn terminal(height: u32, y: u32) -> Terminal {
        let mut t = Terminal::new(Options {
            cols: 10,
            rows: 6,
            ..Options::default()
        })
        .unwrap();
        t.width_px = 100;
        t.height_px = 60;
        let screen = t.screen_mut();
        screen
            .kitty_images
            .add_image(&mut screen.pages, image(10, height))
            .unwrap();
        place(&mut t, 1, Point::active(0, y));
        t
    }

    fn place(t: &mut Terminal, id: u32, point: Point) {
        let screen = t.screen_mut();
        let ptr = screen.pages.track_pin(screen.pages.pin(point).unwrap());
        let p = Placement::new(Location::Pin(ptr));
        screen
            .kitty_images
            .add_placement(&mut screen.pages, 1, id, p)
            .unwrap();
    }

    fn at(t: &Terminal, id: u32, point: Point) -> Placement {
        let screen = t.screen();
        let p = screen.kitty_images.placements[&PlacementKey::external(1, id)];
        let Location::Pin(ptr) = p.location else {
            panic!("expected a pin")
        };
        // SAFETY: the stored placement owns this tracked pin.
        let pin = unsafe { *ptr };
        assert_eq!(screen.pages.point_from_pin(point.tag, pin), Some(point));
        if point.tag == Tag::Screen {
            assert_eq!(screen.pages.point_from_pin(Tag::Active, pin), None);
        }
        p
    }

    // Exercise the same lower-level row operations as Terminal, so these tests
    // can check both phases without invoking a second margin adjustment.
    fn scroll(t: &mut Terminal, delta: isize, op: ScrollOp) {
        let region = t.scrolling_region;
        let state = ScrollMargins::begin(t, delta, op);
        let count = delta
            .unsigned_abs()
            .min(usize::from(region.bottom - region.top) + 1);
        if op == ScrollOp::WindowShift {
            t.screen_mut().cursor_absolute(0, region.bottom);
            for _ in 0..count {
                t.screen_mut().cursor_scroll_above();
            }
        } else if delta == -1 && region.left == 0 && region.right == t.cols - 1 {
            t.screen_mut().cursor_absolute(0, region.bottom);
            t.screen_mut()
                .cursor_scroll_region_up(usize::from(region.bottom - region.top));
        } else {
            t.screen_mut().cursor_absolute(region.left, region.top);
            if delta > 0 {
                t.insert_lines(count);
            } else {
                t.delete_lines(count);
            }
        }
        if let Some(state) = state {
            state.end(t);
        }
    }

    #[test]
    fn scroll_margins_clip_at_top() {
        let mut t = terminal(20, 2);
        t.set_top_and_bottom_margin(2, 5);
        let generation = t.screen().kitty_images.generation;
        scroll(&mut t, -1, ScrollOp::InPlace);
        at(&t, 1, Point::active(0, 1));
        assert_eq!(generation, t.screen().kitty_images.generation);
        scroll(&mut t, -1, ScrollOp::InPlace);
        let p = at(&t, 1, Point::active(0, 1));
        assert_eq!((p.source_y, p.source_height), (10, 10));
        assert_ne!(generation, t.screen().kitty_images.generation);
        scroll(&mut t, -1, ScrollOp::InPlace);
        assert!(t.screen().kitty_images.placements.is_empty());
        assert_eq!(t.screen().kitty_images.images.len(), 1);
    }

    #[test]
    fn scroll_margins_straddling_region_stays_put() {
        let mut t = terminal(30, 0);
        t.set_top_and_bottom_margin(1, 2);
        scroll(&mut t, -1, ScrollOp::WindowShift);
        let p = at(&t, 1, Point::active(0, 0));
        assert_eq!((p.source_y, p.source_height), (0, 0));
    }

    #[test]
    fn scroll_margins_below_region_stays_put() {
        let mut t = terminal(10, 5);
        t.set_top_and_bottom_margin(1, 4);
        scroll(&mut t, -1, ScrollOp::WindowShift);
        scroll(&mut t, -1, ScrollOp::WindowShift);
        at(&t, 1, Point::active(0, 5));
    }

    #[test]
    fn scroll_margins_reverse_index_clips_at_bottom() {
        let mut t = terminal(20, 3);
        t.set_top_and_bottom_margin(2, 5);
        scroll(&mut t, 1, ScrollOp::InPlace);
        let p = at(&t, 1, Point::active(0, 4));
        assert_eq!((p.source_y, p.source_height), (0, 10));
        scroll(&mut t, 1, ScrollOp::InPlace);
        assert!(t.screen().kitty_images.placements.is_empty());
    }

    #[test]
    fn scroll_margins_scaled_placement_clips_proportionally() {
        let mut t = terminal(40, 1);
        let p = t
            .screen_mut()
            .kitty_images
            .placements
            .get_mut(&PlacementKey::external(1, 1))
            .unwrap();
        p.columns = 1;
        p.rows = 2;
        t.set_top_and_bottom_margin(2, 3);
        scroll(&mut t, -1, ScrollOp::InPlace);
        let p = at(&t, 1, Point::active(0, 1));
        assert_eq!(
            (p.source_y, p.source_height, p.rows, p.columns),
            (20, 20, 1, 1)
        );
    }

    #[test]
    fn scroll_margins_respect_columns() {
        let mut t = terminal(10, 2);
        place(&mut t, 2, Point::active(2, 2));
        t.modes.set(Mode::EnableLeftAndRightMargin, true);
        t.set_left_and_right_margin(2, 8);
        scroll(&mut t, -1, ScrollOp::InPlace);
        at(&t, 1, Point::active(0, 2));
        at(&t, 2, Point::active(2, 1));
    }

    #[test]
    fn scroll_margins_insert_delete_lines_leave_placements_alone() {
        let mut t = terminal(10, 2);
        t.set_top_and_bottom_margin(2, 5);
        t.set_cursor_pos(2, 1);
        t.delete_lines(1);
        at(&t, 1, Point::active(0, 2));
        t.insert_lines(1);
        at(&t, 1, Point::active(0, 2));
    }

    #[test]
    fn scroll_without_margins_moves_placement_into_scrollback() {
        let mut t = terminal(20, 0);
        scroll(&mut t, -1, ScrollOp::WindowShift);
        at(&t, 1, Point::screen(0, 0));
    }

    #[test]
    fn scroll_margins_large_scroll_deletes_inside_placement() {
        let mut t = terminal(10, 2);
        t.set_top_and_bottom_margin(2, 5);
        scroll(&mut t, -10, ScrollOp::InPlace);
        assert!(t.screen().kitty_images.placements.is_empty());
    }

    #[test]
    fn scroll_margins_straddling_pin_inside_region_restored() {
        let mut t = terminal(20, 4);
        t.set_top_and_bottom_margin(2, 5);
        scroll(&mut t, -1, ScrollOp::InPlace);
        let p = at(&t, 1, Point::active(0, 4));
        assert_eq!((p.source_y, p.source_height), (0, 0));
    }

    #[test]
    fn scroll_margins_multi_line_scroll_up_with_scrollback() {
        let mut t = terminal(10, 2);
        t.set_top_and_bottom_margin(1, 4);
        scroll(&mut t, -2, ScrollOp::WindowShift);
        at(&t, 1, Point::active(0, 0));
        scroll(&mut t, -2, ScrollOp::WindowShift);
        assert!(t.screen().kitty_images.placements.is_empty());
    }

    #[test]
    fn fully_clipped_parent_releases_pin_and_orphans_but_retains_images() {
        let mut t = terminal(10, 1);
        let screen = t.screen_mut();
        let parent = PlacementKey::external(1, 1);
        let child = Placement::new(Location::Relative(Relative {
            parent,
            horizontal_offset: 0,
            vertical_offset: 1,
        }));
        let pins = screen.pages.count_tracked_pins();
        screen
            .kitty_images
            .add_placement(&mut screen.pages, 1, 2, child)
            .unwrap();
        t.set_top_and_bottom_margin(2, 5);
        scroll(&mut t, -1, ScrollOp::InPlace);
        let screen = t.screen();
        assert!(screen.kitty_images.placements.is_empty());
        assert_eq!(screen.kitty_images.images[&1].placement_count, 0);
        assert_eq!(screen.pages.count_tracked_pins(), pins - 1);
    }

    #[test]
    fn native_bottom_clip_excludes_leading_offset() {
        let mut t = terminal(16, 3);
        let p = t
            .screen_mut()
            .kitty_images
            .placements
            .get_mut(&PlacementKey::external(1, 1))
            .unwrap();
        p.y_offset = 4;
        t.set_top_and_bottom_margin(2, 5);
        scroll(&mut t, 1, ScrollOp::InPlace);
        let p = at(&t, 1, Point::active(0, 4));
        assert_eq!(p.source_height, 6);
    }
}
